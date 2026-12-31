//! Where a frame is painted, and where input comes from.
//!
//! A seam with exactly one provider, bound at the root realm. The terminal is a
//! physical singleton: the region tree can divide it, realms cannot duplicate
//! it. Two implementations ship — a real terminal and a headless recorder —
//! and every test above this line runs against the second one, with no tty.

#[cfg(target_os = "macos")]
#[path = "clipboard_mac.rs"]
mod clipboard_mac;
#[cfg(target_os = "linux")]
#[path = "clipboard_unix.rs"]
mod clipboard_unix;
#[path = "link_pointer.rs"]
mod link_pointer;

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::io::Write;
use std::sync::{Arc, Mutex};

use crate::ansi;
use crate::frame::Frame;
use crate::theme::{Palette, Rgb, Theme};

/// A key the user pressed, in a form a test can construct.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Tab,
    BackTab,
    Esc,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// A function key, `F1`..`F12`.
    ///
    /// Carried as a number rather than twelve variants: nothing here reasons
    /// about *which* one, they are only ever looked up in the binding table.
    F(u8),
}

/// Modifiers, as a set rather than a bitfield so an assertion reads plainly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The Cmd key on macOS (Super/Meta elsewhere). Kept distinct from the
    /// others so a Cmd chord does not collapse to [`Mods::NONE`] and fall
    /// through to typing its letter — the copy reflex `Cmd+C` must not put a `c`
    /// in the field. Only reaches us on terminals that pass the chord through
    /// rather than handling it themselves.
    pub cmd: bool,
}

impl Mods {
    pub const NONE: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
        cmd: false,
    };
    pub const CTRL: Mods = Mods {
        ctrl: true,
        alt: false,
        shift: false,
        cmd: false,
    };
    pub const ALT: Mods = Mods {
        ctrl: false,
        alt: true,
        shift: false,
        cmd: false,
    };
    pub const SHIFT: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: true,
        cmd: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyPress {
    pub key: Key,
    pub mods: Mods,
}

impl KeyPress {
    pub const fn new(key: Key, mods: Mods) -> Self {
        Self { key, mods }
    }
    pub const fn plain(key: Key) -> Self {
        Self::new(key, Mods::NONE)
    }
    pub const fn ch(c: char) -> Self {
        Self::new(Key::Char(c), Mods::NONE)
    }
    pub const fn ctrl(c: char) -> Self {
        Self::new(Key::Char(c), Mods::CTRL)
    }
}

/// What the pointer did, in the only three shapes this UI has a use for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Click {
    /// The primary button went down at this cell.
    Press,
    /// The secondary button went down here.
    ///
    /// Not a second [`Click::Press`]: a press is the start of a caret or a
    /// selection, and a menu would then move the caret every time one was
    /// opened. Two intentions that arrive as the same event shape, told apart
    /// at the only layer that can still tell — the one reading the terminal.
    RightPress,
    /// The primary button went down with shift held: extend the selection
    /// there rather than start a new one. Most terminals keep shift-click for
    /// their own selection while a program has the mouse, so this arrives only
    /// from the ones that pass it on.
    ShiftPress,
    /// The middle button went down here: paste, the way a terminal does it.
    /// Taking the mouse takes this from the terminal too, and people who copy
    /// with a drag paste with this button without thinking about it.
    MiddlePress,
    /// The pointer moved with the button held. What a drag is made of.
    Drag,
    /// …and came up here. A release at the cell it was pressed on is a click;
    /// anywhere else it is the end of a selection.
    Release,
    /// The pointer moved here with nothing held. Not a press and not a drag.
    ///
    /// Reported rather than dropped because the composer's menu is the one
    /// thing in this UI that follows a pointer: it uses this to know which of
    /// its rows the pointer is over. Nothing else reads it, and a move that
    /// changes no row is expected to cost no repaint — which is the only reason
    /// a stream of these is affordable at all.
    Hover,
    WheelUp,
    WheelDown,
}

/// Everything that can arrive from the outside world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Key(KeyPress),
    /// A bracketed paste, delivered whole rather than as N keystrokes.
    Paste(String),
    /// A continuation chunk of a paste that hit [`BURST_CAP`], preserving its
    /// trailing newline explicitly rather than relying on a wall-clock window.
    PasteContinuation(String),
    /// A pointer event at a cell, in the frame's own coordinates.
    Mouse(Click, u16, u16),
    Resize(u16, u16),
    /// The terminal window gained (`true`) or lost focus. Coming back to the
    /// terminal is when a person has just been somewhere else — taking a
    /// screenshot, most often.
    Focus(bool),
    /// The same arrow key `n` times, usually arriving too fast to have been
    /// pressed: what a terminal sends for the wheel when the pointer is handed
    /// back — iTerm2's "scroll wheel sends arrow keys when in alternate screen
    /// mode", Terminal.app's own. Only gathered while the pointer is the
    /// terminal's (`pump_input`); with it ours, the wheel is a mouse event and
    /// an arrow is only ever a key. HiShell's explicit alternate-scroll mode
    /// also routes isolated arrows here (`n = 1`); history uses Ctrl+P/Ctrl+N.
    ArrowBurst {
        up: bool,
        n: usize,
    },
}

/// The terminal, as a seam.
pub trait Surface: Send + Sync {
    fn describe(&self) -> String;
    fn size(&self) -> (u16, u16);
    /// Paint. Must be total: a frame larger than the surface is clipped, never
    /// an error and never a panic.
    fn present(&self, frame: &Frame);
    /// Arm once before the first paint. Real terminals report the first successful
    /// frame flush; headless/custom surfaces do not claim terminal visibility.
    fn time_first_frame(&self, _process: std::time::Instant, _ui: std::time::Instant) {}
    /// Called once on the way out. Restoring the terminal is not optional —
    /// leaving a shell in raw mode is worse than showing no UI at all.
    fn restore(&self) {}

    /// Take this surface's own input stream, once.
    ///
    /// `None` means "read the real terminal" — which is what the terminal
    /// surface says, because its input is the tty. A headless surface returns a
    /// channel it feeds itself, and that is the whole reason the UI can be
    /// driven end to end with no tty, no keyboard and no human.
    fn take_input(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<Input>> {
        None
    }

    /// Observe input for surface-owned feedback.
    fn observe_input(&self, _input: &Input) {}

    /// Observe input and report whether the surface needs the frame repainted.
    fn observe_input_with_repaint(&self, input: &Input) -> bool {
        self.observe_input(input);
        false
    }

    /// What the terminal on the other end can render.
    ///
    /// Detected once, here, because this is the only layer allowed to touch the
    /// environment or the tty — everything above is *given* the answer rather
    /// than asking for it (`caps.rs`, `docs/adr/0008`). A `render` that read
    /// `TERM` would be green on the developer's machine and wrong on the
    /// user's, with no test to say so.
    fn caps(&self) -> crate::caps::Caps {
        crate::caps::Caps::default()
    }

    /// If the first frame used a provisional palette, check once after the
    /// original query deadline. The input stream owns all subsequent reads.
    fn probe_deadline(&self) -> Option<std::time::Instant> {
        None
    }
    fn finish_probe(&self) -> bool {
        false
    }

    /// Take the pointer, or hand it back to the terminal.
    ///
    /// Runtime rather than launch-time on purpose. Reporting the pointer buys a
    /// click that folds a tool call and costs the terminal's own click-drag
    /// selection, and which of those a person wants changes minute to minute —
    /// they are folding now and copying an error message next. A choice that
    /// can only be made by restarting is a choice made once, wrongly.
    fn set_mouse(&self, _on: bool) {}

    /// Whether the pointer is currently ours.
    fn mouse(&self) -> bool {
        false
    }

    /// Whether it is allowed to be ours may have changed
    /// ([`crate::caps::mouse_reported`]): give it up, or take it if that is
    /// what was last asked for. Returns whether it changed hands.
    fn recheck_mouse(&self) -> bool {
        false
    }

    /// Ask for the pointer's *free* motion — the pointer crossing cells with
    /// nothing held — or stop asking for it.
    ///
    /// Separate from [`Surface::set_mouse`] because it is a different trade in
    /// the same currency: the mouse itself is worth taking because a click that
    /// folds a tool call is worth more than a selection gesture, and free
    /// motion is worth taking only for as long as something on screen follows
    /// the pointer. The composer's context menu does — it lights the row the
    /// pointer is over — so it turns this on while it is open and off again
    /// when it closes. Supported terminal surfaces also keep motion enabled
    /// for link hover while they own the mouse. Asking for what is already the
    /// case does nothing.
    fn set_motion(&self, _on: bool) {}

    /// Whether free motion is currently requested.
    fn motion(&self) -> bool {
        false
    }

    /// The mouse mode this side believes the terminal's tracker is in.
    fn pointer_mode(&self) -> crate::ansi::Pointer {
        crate::ansi::Pointer::Terminal
    }

    /// Say the mouse mode again, whether or not this side believes it is
    /// already there.
    ///
    /// The terminal can put its own tracker back without telling us: a session
    /// restore, a tab or split switch, a reset written by anything else that
    /// holds the tty. The obvious answer — ask — is not available, and the
    /// reason is worth writing down because it is not obvious. The query is
    /// `CSI ? 1002 $ p` and the reply is `CSI ? 1002 ; 1 $ y`; crossterm parses
    /// `CSI ?` by looking at the *last* byte and only knows `u` and `c`:
    ///
    /// ```text
    /// b'?' => match buffer[buffer.len() - 1] {
    ///     b'u' => …keyboard flags…, b'c' => …device attributes…, _ => None,
    /// },
    /// ```
    ///
    /// `None` there means "wait for more bytes", and the reader keeps the
    /// buffer — so a `$y` reply never drains, and every real keypress after it
    /// is appended to a sequence that can never parse. Asking the terminal this
    /// question costs the whole input stream.
    ///
    /// Saying the mode again is idempotent — a DECSET for a mode that is already
    /// set changes nothing — so the answer is to repeat rather than to ask.
    /// Nothing goes out while the pointer is believed to be the terminal's:
    /// there is nothing to take back.
    fn heal_mouse(&self) {}

    /// Whether this terminal reports every pointer movement while the mouse is
    /// taken, whether or not motion was asked for. A Windows console does: its
    /// mouse input mode delivers every move as an input record. There an
    /// unrequested move is no sign the terminal reset its tracker — reading it
    /// as one said "the terminal took the mouse back" on every move of a mouse
    /// that was never lost.
    fn reports_every_move(&self) -> bool {
        false
    }

    /// Forget what is believed to be on screen, so the next frame is painted
    /// in full.
    ///
    /// The renderer only sends rows that changed, which is what stops an idle
    /// screen from churning — and which means anything *else* that writes to
    /// this terminal leaves marks that are never painted over, because from
    /// here nothing changed. Before the diff, a full erase every 110ms hid that
    /// class of damage by brute force. This is the way back from it.
    fn forget(&self) {}

    /// Step out of the full screen onto the terminal's own and print `text`
    /// there — the whole conversation, as `/raw` asks — so the terminal's own
    /// scrollback, selection and search work on it. The full screen has no
    /// scrollback: a selection made in it can only ever cover one screenful.
    ///
    /// Until [`Surface::back_from_transcript`] nothing else is written: no
    /// frame, no mouse mode. Returns whether it stepped out at all; a surface
    /// with no screen of its own to step onto does not.
    fn show_transcript(&self, _text: &str) -> bool {
        false
    }

    /// Whether the transcript is up — the loop's cue that a key is the way
    /// back rather than something typed.
    fn showing_transcript(&self) -> bool {
        false
    }

    /// Take the full screen back after [`Surface::show_transcript`] and repaint
    /// it from scratch on the next frame.
    fn back_from_transcript(&self) {}

    /// Hand the terminal back to the shell and stop, as Ctrl+Z does in any
    /// program run from one; the shell's `fg` brings it back, and it returns
    /// then with the screen taken again, to be painted whole. `false` where
    /// there is no job control to stop under — Windows, or a surface with no
    /// terminal — and nothing was done.
    fn suspend(&self) -> bool {
        false
    }

    /// Name the window.
    ///
    /// The surface's job for the same reason the clipboard is: only this layer
    /// may talk to the terminal, and the title belongs to the terminal. Above
    /// this line it is a string, which is what lets a criterion read back what
    /// the window would have been called with no terminal in the room.
    ///
    /// A surface that has no window ignores it.
    fn set_title(&self, _title: &str) {}

    /// Tell the terminal what this program is doing (OSC 7501). What was said
    /// is taken back by [`Surface::suspend`] and [`Surface::restore`].
    fn report_status(&self, _status: crate::program_status::ProgramStatus) {}

    /// Tell a surrounding Herdr the same, and which session to resume
    /// ([`crate::herdr`]). Taken back by the same two.
    fn report_agent(&self, _report: crate::herdr::Report) {}

    /// Put text on the system clipboard.
    ///
    /// The surface's job because it is the only layer that may talk to the
    /// terminal, and the terminal is what has a clipboard — see
    /// [`crate::ansi::set_clipboard`] for why not `pbcopy`.
    ///
    /// The answer says **whether it can be confirmed**, which is not the same
    /// as whether it worked: see [`Copied`].
    fn copy(&self, _text: &str) -> Copied {
        Copied::HandedOver
    }

    /// Take what the clipboard holds as text.
    ///
    /// The reading half of [`Surface::copy`], behind the same seam for the same
    /// reason: a clipboard is the terminal's, so the one layer allowed to touch
    /// the terminal is where `arboard` lives. Above this line pasted text is a
    /// value, which is what lets the paste path be driven end to end with no
    /// clipboard and no human.
    ///
    /// `None` is the ordinary answer — the clipboard holds an image, or holds
    /// nothing — and not a failure. That is why a composer can say "there is no
    /// text in the clipboard" without calling anything an error.
    fn clipboard_text(&self) -> Option<String> {
        None
    }

    /// Whether the person is at another machine than this one, so that the
    /// clipboard here is not theirs. A read then answers only from a display
    /// their connection forwards (`x11_forward`), and `None` otherwise.
    fn remote_clipboard(&self) -> bool {
        false
    }

    /// The clipboard's owner just failed to answer a read, so reads give
    /// `None` without asking it for a short while.
    ///
    /// Lets a paste that came back empty say *why*: "the clipboard holds no
    /// picture" is false when what happened is that nobody answered.
    fn clipboard_unresponsive(&self) -> bool {
        false
    }

    /// Take an image off the system clipboard, as the value the model sees.
    ///
    /// The same seam as [`Surface::copy`], for the same reason and in the other
    /// direction: a clipboard is the terminal's, so the one layer allowed to
    /// touch the terminal is where `arboard` lives. Above this line an
    /// attachment is a value — which is what makes it testable without a
    /// clipboard, without a screenshot tool and without a human: the headless
    /// surface answers with whatever a test put there.
    ///
    /// `None` is the ordinary answer (the clipboard holds text, or nothing),
    /// not an error. Encoding happens here too — one place turns RGBA into the
    /// bytes every provider adapter can carry, rather than three.
    fn clipboard_image(&self) -> Option<atomcode_kernel::message::ImageContent> {
        None
    }

    /// A fingerprint of the picture on the clipboard, or `None` when there is
    /// none — enough to tell "a new picture arrived" from "the same one is
    /// still there", without encoding it the way [`clipboard_image`] does.
    ///
    /// May require a read of the pixels, so the caller spaces its looks
    /// (`crate::clip_hint::LOOK_EVERY`) rather than asking every frame.
    ///
    /// [`clipboard_image`]: Surface::clipboard_image
    fn clipboard_image_mark(&self) -> Option<u64> {
        None
    }

    /// The mark of the picture [`clipboard_image`] just returned, for the paste
    /// that took it. A surface whose mark costs a whole read keeps the one that
    /// came with the picture.
    ///
    /// [`clipboard_image`]: Surface::clipboard_image
    fn clipboard_taken_mark(&self) -> Option<u64> {
        self.clipboard_image_mark()
    }

    /// A failed check gives no evidence that a previously seen image is gone.
    fn clipboard_mark_unavailable(&self) -> bool {
        self.clipboard_unresponsive()
    }

    /// The recorder behind this surface, when it is one. How a test reaches the
    /// frames without the tree having to know it is being tested.
    fn as_any_headless(&self) -> Option<Arc<Headless>> {
        None
    }
}

// ---- headless -----------------------------------------------------------

/// [`Pointer`](crate::ansi::Pointer) as a number, for the two surfaces that
/// keep it in an atomic.
///
/// A value and not a bit pattern: a state added to the enum is a state these
/// have to be taught, rather than a number that silently comes to mean something
/// else. Both surfaces use the same pair, so the recorder and the writer cannot
/// disagree about which state they are in.
fn pointer_state(p: crate::ansi::Pointer) -> u8 {
    use crate::ansi::Pointer;
    match p {
        Pointer::Terminal => 0,
        Pointer::Buttons => 1,
        Pointer::ButtonsAndHover => 2,
    }
}

fn pointer_from_state(n: u8) -> crate::ansi::Pointer {
    use crate::ansi::Pointer;
    match n {
        1 => Pointer::Buttons,
        2 => Pointer::ButtonsAndHover,
        _ => Pointer::Terminal,
    }
}

/// A surface that paints into memory and remembers everything.
///
/// The whole automated loop rests on this: no tty, no escape-sequence guessing,
/// and every frame kept so a test can assert on the *sequence* rather than only
/// on the end state.
#[derive(Debug)]
pub struct Headless {
    size: Mutex<(u16, u16)>,
    frames: Mutex<Vec<Frame>>,
    keys: tokio::sync::mpsc::UnboundedSender<Input>,
    incoming: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Input>>>,
    /// What a scripted clipboard holds. A real one cannot be scripted, so
    /// without this the paste path would only ever be tested by hand — which
    /// means never, on the path where "no image in the clipboard" is the
    /// ordinary case.
    clipboard: Mutex<Option<atomcode_kernel::message::ImageContent>>,
    /// What a scripted clipboard holds as text. Separate from the image above
    /// because they are separate clipboard flavours, and a test that says "the
    /// clipboard holds text" must not also be saying "it holds a picture".
    clipboard_text: Mutex<Option<String>>,
    /// Whether the scripted clipboard plays an owner that does not answer.
    clipboard_unresponsive: std::sync::atomic::AtomicBool,
    mac_clipboard: std::sync::atomic::AtomicBool,
    /// What the window would have been called. `None` until something names it.
    title: Mutex<Option<String>>,
    /// Every status reported, in order.
    statuses: Mutex<Vec<crate::program_status::ProgramStatus>>,
    agent_reports: Mutex<Vec<crate::herdr::Report>>,
    /// A weak handle back to the `Arc` this lives in, so a consumer holding
    /// `Arc<dyn Surface>` can get the recorder back without downcasting.
    me: Mutex<Option<std::sync::Weak<Headless>>>,
    /// Whether free motion is being asked for, as a real terminal would have
    /// been told. Kept so a test can assert the request went out at all: the
    /// events a menu consumes are scripted here, and a scripted event says
    /// nothing about whether a terminal would ever have sent one.
    ///
    /// The intents, not the state — the state is derived by [`Headless::pointer`]
    /// exactly the way the terminal's is, so a test cannot pass on a pair of
    /// flags that the terminal would never have been put into.
    grab: std::sync::atomic::AtomicBool,
    /// Whether the mouse was last asked for, allowed or not.
    wanted: std::sync::atomic::AtomicBool,
    hover: std::sync::atomic::AtomicBool,
    /// Which setting of the mouse tracker this surface last said it was in.
    state: std::sync::atomic::AtomicU8,
    /// Every mouse-mode escape the real terminal would have received, in order.
    ///
    /// The bytes rather than another flag, because the bug this exists to catch
    /// was in the *sequence*: closing the menu sent `1003l` on its own, which a
    /// terminal reads as "no mouse at all", while the flag it was asserted
    /// against said the same thing either way.
    escapes: Mutex<Vec<String>>,
    /// What `/raw` printed on the terminal's own screen, while it is up.
    transcript: Mutex<Option<String>>,
    /// How many times it was asked to stop for the shell (Ctrl+Z).
    suspended: std::sync::atomic::AtomicUsize,
}

impl Headless {
    pub fn new(w: u16, h: u16) -> Arc<Self> {
        let (keys, incoming) = tokio::sync::mpsc::unbounded_channel();
        let me = Arc::new(Self {
            size: Mutex::new((w, h)),
            frames: Mutex::new(Vec::new()),
            keys,
            incoming: Mutex::new(Some(incoming)),
            clipboard: Mutex::new(None),
            clipboard_text: Mutex::new(None),
            clipboard_unresponsive: std::sync::atomic::AtomicBool::new(false),
            mac_clipboard: std::sync::atomic::AtomicBool::new(false),
            title: Mutex::new(None),
            statuses: Mutex::default(),
            agent_reports: Mutex::default(),
            me: Mutex::new(None),
            grab: std::sync::atomic::AtomicBool::new(true),
            wanted: std::sync::atomic::AtomicBool::new(true),
            hover: std::sync::atomic::AtomicBool::new(false),
            state: std::sync::atomic::AtomicU8::new(pointer_state(crate::ansi::Pointer::Buttons)),
            escapes: Mutex::new(Vec::new()),
            transcript: Mutex::new(None),
            suspended: std::sync::atomic::AtomicUsize::new(0),
        });
        *me.me.lock().expect("headless poisoned") = Some(Arc::downgrade(&me));
        me
    }

    /// What the window is called, for a criterion about the title.
    pub fn title(&self) -> Option<String> {
        self.title.lock().expect("headless poisoned").clone()
    }

    /// Every status the terminal was told, oldest first.
    pub fn statuses(&self) -> Vec<crate::program_status::ProgramStatus> {
        self.statuses.lock().expect("headless poisoned").clone()
    }

    /// Every report meant for Herdr, oldest first.
    pub fn agent_reports(&self) -> Vec<crate::herdr::Report> {
        self.agent_reports
            .lock()
            .expect("headless poisoned")
            .clone()
    }

    /// Model a Mac terminal that keeps Cmd+V for itself. Set before launch.
    pub fn use_mac_clipboard(&self) {
        self.mac_clipboard
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Put an image on the scripted clipboard — a screenshot, for a test.
    pub fn set_clipboard_image(&self, image: atomcode_kernel::message::ImageContent) {
        *self.clipboard.lock().expect("headless poisoned") = Some(image);
    }

    /// Empty it again, so the "nothing to paste" path is reachable too.
    pub fn clear_clipboard(&self) {
        *self.clipboard.lock().expect("headless poisoned") = None;
    }

    /// Play a clipboard whose owner does not answer: reads come back empty and
    /// [`Surface::clipboard_unresponsive`] says so, as after a timed-out read.
    pub fn set_clipboard_unresponsive(&self, on: bool) {
        self.clipboard_unresponsive
            .store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Put text on the scripted clipboard, as a test would after copying from
    /// another window. What a real clipboard is for, scripted.
    pub fn set_clipboard_text(&self, text: impl Into<String>) {
        *self.clipboard_text.lock().expect("headless poisoned") = Some(text.into());
    }

    /// How many times Ctrl+Z stopped this surface for the shell.
    pub fn suspended(&self) -> usize {
        self.suspended.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// What `/raw` printed on the terminal's own screen, while it is up.
    pub fn transcript_text(&self) -> Option<String> {
        self.transcript.lock().expect("headless poisoned").clone()
    }

    /// What a copy under test put on the clipboard. Text, so a test can assert
    /// the words rather than that "something" was written.
    pub fn clipboard_text(&self) -> Option<String> {
        self.clipboard_text
            .lock()
            .expect("headless poisoned")
            .clone()
    }

    /// Feed a pointer event, the way the terminal would.
    ///
    /// A scripted mouse, for the same reason as the scripted clipboard: the
    /// right-button path is otherwise only ever exercised by a hand.
    pub fn pointer(&self, click: Click, x: u16, y: u16) {
        let _ = self.keys.send(Input::Mouse(click, x, y));
    }

    /// The window gains or loses focus, the way the terminal would say so.
    pub fn focus(&self, gained: bool) {
        let _ = self.keys.send(Input::Focus(gained));
    }

    /// The wheel, as a terminal with the pointer handed back sends it — the
    /// same arrow `n` times, which the reader gathers into one
    /// [`Input::ArrowBurst`] (`pump_input`). Scripted at that level because the
    /// gathering is judged on its own, against real timing.
    pub fn arrows(&self, up: bool, n: usize) {
        let _ = self.keys.send(Input::ArrowBurst { up, n });
    }

    /// Press a key.
    pub fn press(&self, press: KeyPress) {
        let _ = self.keys.send(Input::Key(press));
    }

    /// Type a line and submit it — the single most common scripted gesture.
    pub fn type_line(&self, text: &str) {
        for c in text.chars() {
            self.press(KeyPress::ch(c));
        }
        self.press(KeyPress::plain(Key::Enter));
    }

    /// Type without submitting, for asserting on a half-finished line.
    pub fn type_text(&self, text: &str) {
        for c in text.chars() {
            self.press(KeyPress::ch(c));
        }
    }

    pub fn paste(&self, text: &str) {
        let _ = self.keys.send(Input::Paste(text.to_string()));
    }

    /// Wait until the screen stops changing.
    ///
    /// A quiescence predicate, not a sleep: `settle` that timed out would be a
    /// test that passes while nothing happened, so the caller gets `false` and
    /// is expected to fail on it.
    pub async fn settle(&self, quiet_for: std::time::Duration, limit: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        let mut last = self.frame_count();
        let mut still = std::time::Instant::now();
        while start.elapsed() < limit {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            let now = self.frame_count();
            if now != last {
                last = now;
                still = std::time::Instant::now();
            } else if still.elapsed() >= quiet_for {
                return true;
            }
        }
        false
    }

    pub fn resize(&self, w: u16, h: u16) {
        *self.size.lock().expect("headless poisoned") = (w, h);
    }

    /// Every frame painted, in order.
    pub fn frames(&self) -> Vec<Frame> {
        self.frames.lock().expect("headless poisoned").clone()
    }

    pub fn frame_count(&self) -> usize {
        self.frames.lock().expect("headless poisoned").len()
    }

    pub fn last(&self) -> Option<Frame> {
        self.frames
            .lock()
            .expect("headless poisoned")
            .last()
            .cloned()
    }

    /// The last frame as plain rows — what a person would see.
    pub fn screen(&self) -> Vec<String> {
        self.last().map(|f| f.rows()).unwrap_or_default()
    }

    /// The last frame as one string, for `contains` assertions.
    pub fn text(&self) -> String {
        self.screen().join("\n")
    }

    /// The bytes the real terminal would have received for the last frame.
    /// The input to the external oracle.
    pub fn bytes(&self) -> String {
        self.last().map(|f| ansi::encode(&f)).unwrap_or_default()
    }

    /// Every mouse-mode escape the real terminal would have received, in order.
    ///
    /// What `motion()` cannot say. Closing the menu owes the terminal a `1002h`
    /// — the tracker it just cleared — and a flag that reads `false` either way
    /// cannot tell that apart from handing the pointer back for good.
    pub fn escapes(&self) -> Vec<String> {
        self.escapes.lock().expect("headless poisoned").clone()
    }

    /// The state this surface last said the terminal's tracker was in.
    ///
    /// The semantic view of [`Headless::escapes`]: the bytes say what was
    /// written, this says what it means. A test that cares about behaviour wants
    /// this one, and a test that cares about the wire wants the other.
    pub fn pointer_mode(&self) -> crate::ansi::Pointer {
        pointer_from_state(self.state.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Record the escape that moves the tracker to where the intents say it
    /// should be — the same derivation, and the same "only when it changes", as
    /// the terminal surface's.
    fn record_pointer(&self) {
        use std::sync::atomic::Ordering;
        let want = crate::ansi::Pointer::from_intents(
            self.grab.load(Ordering::SeqCst),
            self.hover.load(Ordering::SeqCst),
        );
        let Some(escape) = want.escape_from(self.pointer_mode()) else {
            return;
        };
        self.state.store(pointer_state(want), Ordering::SeqCst);
        self.escapes
            .lock()
            .expect("headless poisoned")
            .push(escape.to_string());
    }

    pub fn clear(&self) {
        self.frames.lock().expect("headless poisoned").clear();
    }
}

impl Surface for Headless {
    fn caps(&self) -> crate::caps::Caps {
        let mut caps = crate::caps::Caps::default();
        if self
            .mac_clipboard
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            caps.paste_image = crate::caps::PasteImage::Mac;
        }
        caps
    }
    fn describe(&self) -> String {
        "headless (frames kept in memory)".into()
    }
    fn size(&self) -> (u16, u16) {
        *self.size.lock().expect("headless poisoned")
    }
    fn present(&self, frame: &Frame) {
        // Nothing reaches a screen that is not up, as with the terminal.
        if self.showing_transcript() {
            return;
        }
        self.frames
            .lock()
            .expect("headless poisoned")
            .push(frame.clone());
    }
    fn take_input(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<Input>> {
        self.incoming.lock().expect("headless poisoned").take()
    }
    fn show_transcript(&self, text: &str) -> bool {
        *self.transcript.lock().expect("headless poisoned") = Some(text.to_string());
        true
    }
    fn showing_transcript(&self) -> bool {
        self.transcript.lock().expect("headless poisoned").is_some()
    }
    fn back_from_transcript(&self) {
        *self.transcript.lock().expect("headless poisoned") = None;
    }
    fn suspend(&self) -> bool {
        self.suspended
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }
    fn set_title(&self, title: &str) {
        *self.title.lock().expect("headless poisoned") = Some(title.to_string());
    }
    fn report_status(&self, status: crate::program_status::ProgramStatus) {
        self.statuses
            .lock()
            .expect("headless poisoned")
            .push(status);
    }
    fn report_agent(&self, report: crate::herdr::Report) {
        self.agent_reports
            .lock()
            .expect("headless poisoned")
            .push(report);
    }
    /// The scripted clipboard is one text buffer: a copy writes it and a paste
    /// reads it, so the round trip a person performs works with no clipboard,
    /// and a test can watch either end.
    fn copy(&self, text: &str) -> Copied {
        if text.is_empty() {
            return Copied::HandedOver;
        }
        *self.clipboard_text.lock().expect("headless poisoned") = Some(text.to_string());
        // 这块「终端」就是那个剪贴板,所以它确实收下了。
        Copied::Here
    }
    fn clipboard_text(&self) -> Option<String> {
        if self.clipboard_unresponsive() {
            return None;
        }
        self.clipboard_text
            .lock()
            .expect("headless poisoned")
            .clone()
    }
    fn clipboard_unresponsive(&self) -> bool {
        self.clipboard_unresponsive
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    fn clipboard_image(&self) -> Option<atomcode_kernel::message::ImageContent> {
        if self.clipboard_unresponsive() {
            return None;
        }
        self.clipboard.lock().expect("headless poisoned").clone()
    }
    fn clipboard_image_mark(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        if self.clipboard_unresponsive() {
            return None;
        }
        let image = self.clipboard.lock().expect("headless poisoned").clone()?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        image.data.hash(&mut hasher);
        Some(hasher.finish())
    }
    /// Recorded rather than written anywhere, which is the point: a scripted
    /// pointer already delivers the events a menu reads, so without recording
    /// the request a test could not tell "the menu asked for motion" from "the
    /// menu was handed motion by a test that assumed a terminal would".
    ///
    /// The bytes the terminal surface would have written, not just the flag, so
    /// the same test can see *what* was asked for — which is the whole
    /// difference between staying in button reporting and giving the pointer up.
    ///
    /// `set_mouse` is here for the same reason, and has the same shape as the
    /// terminal's: this surface has to model *both* intents, because the state
    /// that matters is derived from the pair rather than from either one.
    fn set_mouse(&self, on: bool) {
        use std::sync::atomic::Ordering;
        // Settings updates and explicit toggles share the same effective gate:
        // what tmux keeps from us must not be bypassed by a later refresh.
        self.wanted.store(on, Ordering::SeqCst);
        let on = on && crate::caps::mouse_reported();
        if self.grab.swap(on, Ordering::SeqCst) == on {
            return;
        }
        // Same as the terminal: handing the pointer back takes the hover with
        // it, so the two sides cannot disagree about what was asked for.
        if !on {
            self.hover.store(false, Ordering::SeqCst);
        }
        self.record_pointer();
    }
    fn mouse(&self) -> bool {
        self.grab.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn recheck_mouse(&self) -> bool {
        let before = self.mouse();
        self.set_mouse(self.wanted.load(std::sync::atomic::Ordering::SeqCst));
        self.mouse() != before
    }
    fn set_motion(&self, on: bool) {
        use std::sync::atomic::Ordering;
        if self.hover.swap(on, Ordering::SeqCst) == on {
            return;
        }
        self.record_pointer();
    }
    fn motion(&self) -> bool {
        self.pointer_mode() == crate::ansi::Pointer::ButtonsAndHover
    }
    fn pointer_mode(&self) -> crate::ansi::Pointer {
        Headless::pointer_mode(self)
    }
    /// Recorded like every other mouse escape, so a test can see the repetition
    /// the real terminal would have received — and so the two surfaces cannot
    /// drift apart on *whether* they heal.
    fn heal_mouse(&self) {
        use std::sync::atomic::Ordering;
        if !self.grab.load(Ordering::SeqCst) {
            return;
        }
        let bytes = self.pointer_mode().escape().to_string();
        self.escapes.lock().expect("headless poisoned").push(bytes);
    }
    fn as_any_headless(&self) -> Option<Arc<Headless>> {
        self.me
            .lock()
            .expect("headless poisoned")
            .clone()?
            .upgrade()
    }
}

// ---- a real terminal ----------------------------------------------------

/// The alternate screen, restored on drop.
///
/// Full-screen rather than inline because folding a settled block, and putting
/// a panel beside the transcript, both require the whole stream to stay
/// addressable — native scrollback is not. See `docs/adr/0006`.
pub struct Terminal {
    raw: bool,
    /// The Herdr pane this screen is in, if it is in one.
    herdr: Option<crate::herdr::Herdr>,
    /// Which setting the terminal's mouse tracker is on, as this side believes.
    ///
    /// One enum rather than `mouse` and `motion` flags, because the terminal
    /// keeps one tracker: two booleans here can say "no hover and no buttons",
    /// which is not a state the two intents can add up to, and which the old
    /// pair expressed by accident — it thought it was in 1002 while the
    /// terminal had left reporting entirely.
    ///
    /// This is the record of what was *told*; the two intents it is derived from
    /// are [`Terminal::grab`] and [`Terminal::hover`]. Both have to be kept,
    /// because the loop asks for the hover on every iteration and a derived
    /// value alone cannot tell "already there" from "asked for again".
    state: std::sync::atomic::AtomicU8,
    /// Whether the pointer is ours at all.
    grab: std::sync::atomic::AtomicBool,
    /// Whether the mouse was last asked for, allowed or not.
    wanted: std::sync::atomic::AtomicBool,
    /// Whether the thing that follows the pointer asked for free motion.
    hover: std::sync::atomic::AtomicBool,
    caps: Mutex<crate::caps::Caps>,
    #[cfg(unix)]
    pending_probe: Mutex<Option<crossterm::event::PendingCapabilities>>,
    painted: LastPainted,
    startup: Mutex<Option<(std::time::Instant, std::time::Instant)>>,
    link_hover: Mutex<link_pointer::LinkHover>,
    // X11 owns clipboard data in the writing process. Keep its event loop alive
    // until this terminal is dropped rather than losing the selection on return.
    #[cfg(target_os = "linux")]
    clipboard: Mutex<Option<system_clipboard::Clipboard>>,
    #[cfg(target_os = "macos")]
    image_marks: clipboard_mac::ImageMarks,
    /// Whether `/raw` has stepped out onto the terminal's own screen
    /// ([`Surface::show_transcript`]): while it has, nothing is written.
    away: std::sync::atomic::AtomicBool,
    /// Where stderr was sent while we hold the screen, and the descriptor it
    /// came from. See [`Terminal::take_stderr`].
    stderr: Option<StderrHeld>,
    /// Columns at the right edge never drawn into: one on a classic Windows
    /// console, none anywhere else. See [`edge_margin`].
    margin: u16,
}

/// The real stderr, set aside, and the file it was pointed at instead.
#[cfg(unix)]
struct StderrHeld {
    original: std::os::fd::RawFd,
    path: std::path::PathBuf,
}

#[cfg(not(unix))]
struct StderrHeld;

impl Terminal {
    /// The bytes this frame would send, given what is already on the screen —
    /// and the record of it, so the next frame can be a diff too.
    ///
    /// The previous frame goes in as the *input* to encoding, not just to the
    /// diff that follows it: an unchanged row is skipped before it is escaped
    /// and clipped, which is where the per-frame cost was.
    fn patch(&self, frame: &Frame) -> String {
        let mut last = self.painted.0.lock().expect("last frame poisoned");
        let next = ansi::Lines::of(frame, self.caps(), last.as_ref());
        let out = next.patch_from(last.as_ref());
        *last = Some(next);
        out
    }
}

/// Turn on the Windows console's VT output processing, so the ANSI this
/// renderer writes straight to stdout is interpreted rather than printed.
///
/// crossterm enables this flag the first time anything goes through its
/// `execute!`/`queue!` command layer (`ansi_support::supports_ansi` →
/// `SetConsoleMode(ENABLE_VIRTUAL_TERMINAL_PROCESSING)`), which is how the old
/// renderer got it for free. This one never uses that layer — it emits its own
/// diffed ANSI — so on a legacy console host (Windows PowerShell 5.1 / classic
/// conhost, where the flag defaults off) every escape leaked as literal text:
/// `\x1b[?1049h`, `\x1b[?25l`, the mouse-tracking toggles, all of it, painted
/// across the screen instead of acted on. `enable_raw_mode` does not help —
/// that only clears line/echo/processed input on the *input* handle.
///
/// `supports_ansi()` asks for the flag on the current stdout handle and caches
/// the outcome behind a `Once`, so calling it before each `enter` is free after
/// the first. Harmless when the flag is already on (Windows Terminal, modern
/// conhost) or cannot be set (stdout is a pipe, a very old host): there it
/// changes nothing, it does not make the leak worse. A no-op off Windows, where
/// the terminal interprets VT regardless.
///
/// For a caller that only needs the flag on; [`Terminal::enter`] needs the
/// answer too and asks [`console_speaks_ansi`] directly.
#[cfg(unix)]
fn enable_vt_output() {
    let _ = console_speaks_ansi();
}

/// Whether this console executes the escape sequences this screen is drawn in.
///
/// On Windows that is a console **mode**, not a property of the window:
/// `ENABLE_VIRTUAL_TERMINAL_PROCESSING` on the output handle. Windows Terminal
/// and VS Code turn it on; the console a plain Windows 10 PowerShell window
/// opens in does not, and there every byte of every sequence is printed as
/// text — a screenful of `[?1002h[47;3H…` with the conversation lost inside it.
/// `enable_raw_mode` only touches the input side, and the classic screen got
/// the mode turned on as a side effect of drawing through crossterm's
/// commands, which this screen does not use. So it is asked for here, once
/// (crossterm remembers the answer), and the answer says whether it took.
///
/// `false` only on a Windows console too old to have the mode at all; anywhere
/// else this screen's sequences are what the terminal speaks.
///
/// crossterm's answer alone is not enough: when turning the mode on fails it
/// still says yes if `TERM` is set (for Git Bash's mintty, which is no console
/// at all), and `TERM=xterm` is what Git and MSYS leave in many Windows
/// developers' environment. On a console too old for the mode that was a yes,
/// and the screenful of escape text again. So where the output *is* a console,
/// its mode is read back and is the answer ([`speaks_ansi_given`]).
pub fn console_speaks_ansi() -> bool {
    #[cfg(windows)]
    {
        // First, so the mode is asked for before it is read back.
        let crossterm_said = crossterm::ansi_support::supports_ansi();
        speaks_ansi_given(crossterm_said, win_console::output_vt_mode())
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// What the console's own mode says, over what crossterm said: `Some(on)` when
/// the output is a console (its `ENABLE_VIRTUAL_TERMINAL_PROCESSING` bit, read
/// after crossterm asked for it), `None` when it is not one — a pipe, or a
/// pseudo-terminal like mintty's — where crossterm's `TERM` reading is the
/// only answer there is.
#[cfg_attr(not(windows), allow(dead_code))]
fn speaks_ansi_given(crossterm_said: bool, console_vt: Option<bool>) -> bool {
    console_vt.unwrap_or(crossterm_said)
}

/// Keep the console's byte encoding aligned with the UTF-8 this surface writes.
/// Code pages are shared with child processes, so startup alone cannot keep
/// this true after a native/Cygwin tool has used the same console. Returns true
/// when output encoding was repaired and an existing frame needs repainting.
pub fn ensure_console_utf8() -> bool {
    #[cfg(windows)]
    {
        win_console::ensure_utf8()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(any(windows, test))]
fn require_console_io(supported: bool) -> std::io::Result<()> {
    if supported {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            pt(PMsg::TuiWindowsInteractiveModeRequiresConsoleInput),
        ))
    }
}

#[cfg(any(windows, test))]
fn require_utf8_code_pages(input: u32, output: u32) -> std::io::Result<()> {
    if input == 65001 && output == 65001 {
        return Ok(());
    }
    Err(std::io::Error::other(
        pt(PMsg::TuiSetWindowsConsoleUtfCodePages {
            input: &input.to_string(),
            output: &output.to_string(),
        })
        .into_owned(),
    ))
}

/// Check the input/output transport before launching either Windows screen.
/// Headless callers do not need console records and should skip this check.
pub fn validate_interactive_io() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        require_console_io(win_console::has_console_io())?;
        win_console::ensure_utf8();
        let (input, output) = win_console::code_pages();
        require_utf8_code_pages(input, output)?;
    }
    Ok(())
}

/// The kernel32 calls for console modes, encoding and palette. kernel32 is
/// linked by the standard library on Windows already, so declaring them costs
/// no new dependency.
#[cfg(windows)]
mod win_console {
    type Handle = *mut core::ffi::c_void;
    /// `(DWORD)-11`.
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    const ENABLE_WRAP_AT_EOL_OUTPUT: u32 = 0x0002;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: Handle, mode: u32) -> i32;
        fn GetConsoleScreenBufferInfoEx(console: Handle, info: *mut ScreenBufferInfoEx) -> i32;
        fn GetOEMCP() -> u32;
        fn GetConsoleCP() -> u32;
        fn GetConsoleOutputCP() -> u32;
        fn SetConsoleCP(code_page: u32) -> i32;
        fn SetConsoleOutputCP(code_page: u32) -> i32;
        fn GetFileType(file: Handle) -> u32;
        fn GetLastError() -> u32;
    }

    pub(super) fn code_pages() -> (u32, u32) {
        // SAFETY: these functions take no pointers and retain nothing.
        unsafe { (GetConsoleCP(), GetConsoleOutputCP()) }
    }

    pub(super) fn ensure_utf8() -> bool {
        const UTF8: u32 = 65001;
        // SAFETY: these APIs read/set the attached console's code pages,
        // which are shared with other processes attached to that console.
        // Zero means no attached console, so there is no code page to change.
        unsafe {
            let input = GetConsoleCP();
            if is_console(STD_INPUT_HANDLE) && input != 0 && input != UTF8 {
                SetConsoleCP(UTF8);
            }
            let output = GetConsoleOutputCP();
            is_console(STD_OUTPUT_HANDLE)
                && output != 0
                && output != UTF8
                && SetConsoleOutputCP(UTF8) != 0
        }
    }

    fn is_console(which: u32) -> bool {
        // Inspect the actual standard handle. Opening CONIN$/CONOUT$ instead
        // can succeed against a hidden console unrelated to the visible PTY.
        // SAFETY: the handle is borrowed; the API only writes the local mode.
        unsafe {
            let handle = GetStdHandle(which);
            let mut mode = 0;
            !handle.is_null() && handle as isize != -1 && GetConsoleMode(handle, &mut mode) != 0
        }
    }

    pub(super) fn has_console_io() -> bool {
        is_console(STD_INPUT_HANDLE) && is_console(STD_OUTPUT_HANDLE)
    }

    pub(super) fn diagnostics() -> Vec<String> {
        // Read the actual standard handles, not CONOUT$: a Cygwin pipe and an
        // attached hidden console can coexist but have different output paths.
        // SAFETY: the APIs only inspect borrowed handles and write to locals.
        unsafe {
            let mut lines = vec![format!(
                "  Windows console code pages: input={} output={}",
                GetConsoleCP(),
                GetConsoleOutputCP()
            )];
            for (label, which) in [
                ("stdin", 0xFFFF_FFF6),
                ("stdout", STD_OUTPUT_HANDLE),
                ("stderr", 0xFFFF_FFF4),
            ] {
                let handle = GetStdHandle(which);
                if handle.is_null() || handle as isize == -1 {
                    lines.push(format!("  {label}: unavailable"));
                    continue;
                }
                let kind = match GetFileType(handle) {
                    1 => "disk",
                    2 => "character",
                    3 => "pipe",
                    _ => "unknown",
                };
                let mut mode = 0;
                let detail = if GetConsoleMode(handle, &mut mode) != 0 {
                    format!("0x{mode:08x}")
                } else {
                    format!("unavailable (win32-error={})", GetLastError())
                };
                lines.push(format!("  {label}: type={kind} console-mode={detail}"));
            }
            lines
        }
    }

    /// Whether the system's console code page is Chinese, Japanese or Korean —
    /// what decides the console's default font, and so whether it draws East
    /// Asian ambiguous characters two cells wide. The OEM page and not the
    /// console's output page: the launcher sets that to UTF-8 at startup.
    pub(super) fn cjk_codepage() -> bool {
        // SAFETY: no arguments, returns a number.
        matches!(unsafe { GetOEMCP() }, 932 | 936 | 949 | 950)
    }

    /// `CONSOLE_SCREEN_BUFFER_INFOEX`.
    #[repr(C)]
    struct ScreenBufferInfoEx {
        size: u32,
        buffer_size: [i16; 2],
        cursor: [i16; 2],
        attributes: u16,
        window: [i16; 4],
        maximum_window: [i16; 2],
        popup_attributes: u16,
        fullscreen_supported: i32,
        color_table: [u32; 16],
    }

    /// The standard output console's current attributes and colour table;
    /// `None` when it is not a console.
    pub(super) fn colours() -> Option<(u16, [u32; 16])> {
        // SAFETY: the struct is the documented layout, zeroed, with its size
        // field set as the API requires; the call writes into it and keeps no
        // pointer. The handle is only passed on.
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() || handle as isize == -1 {
                return None;
            }
            let mut info: ScreenBufferInfoEx = std::mem::zeroed();
            info.size = std::mem::size_of::<ScreenBufferInfoEx>() as u32;
            if GetConsoleScreenBufferInfoEx(handle, &mut info) == 0 {
                return None;
            }
            Some((info.attributes, info.color_table))
        }
    }

    /// Whether the console found its output wrapping at the end of a row, read
    /// the first time this screen turned it off: 0 not yet read, 1 off, 2 on.
    static WRAP_FOUND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    /// Turn the output's wrap at the end of a row off, or back to what it was.
    ///
    /// The console-API side of `?7l`, which Win10's conhost does not honour:
    /// there a row one cell too long — one ambiguous `·` counted narrow — was
    /// wrapped onto the next, and on the bottom row that scrolled the whole
    /// screen up a row, every frame. Off, an overlong row loses its tail and
    /// nothing moves. Nothing where standard output is no console.
    pub(super) fn wrap_at_eol(on: bool) {
        use std::sync::atomic::Ordering;
        // SAFETY: as in `output_vt_mode`; `SetConsoleMode` takes the handle and
        // a value and keeps neither.
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() || handle as isize == -1 {
                return;
            }
            let mut mode = 0u32;
            if GetConsoleMode(handle, &mut mode) == 0 {
                return;
            }
            let found = WRAP_FOUND.load(Ordering::SeqCst);
            let want = if on {
                // Back to what it was — on, unless it was found off.
                if found == 1 {
                    return;
                }
                mode | ENABLE_WRAP_AT_EOL_OUTPUT
            } else {
                if found == 0 {
                    let was = if mode & ENABLE_WRAP_AT_EOL_OUTPUT != 0 {
                        2
                    } else {
                        1
                    };
                    WRAP_FOUND.store(was, Ordering::SeqCst);
                }
                mode & !ENABLE_WRAP_AT_EOL_OUTPUT
            };
            if want != mode {
                SetConsoleMode(handle, want);
            }
        }
    }

    /// Whether the standard output's console executes VT sequences; `None`
    /// when standard output is not a console.
    pub(super) fn output_vt_mode() -> Option<bool> {
        // SAFETY: `GetStdHandle` takes a constant and returns a handle we only
        // pass on; `GetConsoleMode` writes one `u32` through a pointer to a
        // local. Neither keeps either pointer.
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() || handle as isize == -1 {
                return None;
            }
            let mut mode = 0u32;
            if GetConsoleMode(handle, &mut mode) == 0 {
                return None;
            }
            Some(mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0)
        }
    }
}

/// The pointer a screen starts with, and whether it holds the mouse — one
/// answer, so what the terminal is told and what later re-statements start
/// from cannot disagree (see [`Terminal::enter`]).
fn starting_pointer(asked: bool, reported: bool) -> (ansi::Pointer, bool) {
    let mouse = asked && reported;
    let pointer = if mouse {
        ansi::Pointer::Buttons
    } else {
        ansi::Pointer::Terminal
    };
    (pointer, mouse)
}

pub(crate) enum ProbeMode {
    /// A synchronous caller may read capabilities only once, before drawing.
    Complete,
    /// The event loop can repaint, or the caller explicitly reports a snapshot.
    Provisional,
}

impl Terminal {
    /// Take the screen. `theme` forces a palette; `None` means ask the terminal
    /// what colour it is and follow the answer. `overrides` is what this build
    /// says about the terminal over what detection found.
    pub fn enter(
        theme: Option<Theme>,
        mouse: bool,
        overrides: crate::caps::Overrides,
    ) -> std::io::Result<Self> {
        Self::enter_with_probe(theme, mouse, overrides, ProbeMode::Complete)
    }

    pub(crate) fn enter_with_probe(
        theme: Option<Theme>,
        mouse: bool,
        overrides: crate::caps::Overrides,
        mode: ProbeMode,
    ) -> std::io::Result<Self> {
        // The Windows event reader consumes console records, not PTY bytes.
        // Reject a split transport before enabling mouse reports or touching
        // a hidden console's modes. Otherwise reports reach the shell unread.
        validate_interactive_io()?;
        ensure_console_utf8();
        // Before a single byte is written: a console that will not execute
        // the sequences gets none of them, rather than a screenful of text.
        if !console_speaks_ansi() {
            return Err(std::io::Error::other(pt(
                PMsg::TuiConsoleDrawEscapeSequencesUseAnsi,
            )));
        }
        crate::terminal_modes::take_input()?;
        let mut setup = TerminalSetup {
            armed: true,
            screen: false,
        };
        crossterm::terminal::enable_raw_mode()?;
        // Keep ownership through the palette probe and stderr redirect so a
        // worker cannot restore a half-entered screen.
        let mut out = arm_panic_restore();
        setup.screen = true;
        #[cfg(unix)]
        arm_signal_restore();
        out.write_all(ansi::enter().as_bytes())?;
        if crate::caps::wants_keyboard_protocol() {
            out.write_all(ansi::KEYS_ON.as_bytes())?;
        }
        // Before anything names the window, so leaving can put back whatever a
        // person had called it.
        out.write_all(ansi::SAVE_TITLE.as_bytes())?;
        // A terminal that reports no mouse keeps it from the first frame: asked
        // to report, HarmonyOS's stops its own selection and sends nothing.
        //
        // Decided once, here, and kept as `grab` below as well as written out:
        // `grab` is what every later re-statement of the pointer starts from
        // (`refresh_pointer`, e.g. hover turning on under `/webui`'s link). It
        // used to keep the *asked-for* value while the terminal was told off,
        // so the first re-statement took the mouse back and selection died.
        let link_terminal = link_pointer::detect();
        let wanted = mouse && crate::caps::take_mouse_at_start();
        let (_, mouse) = starting_pointer(wanted, crate::caps::mouse_reported());
        let pointer = ansi::Pointer::from_intents(
            mouse,
            link_terminal != link_pointer::TerminalKind::Unsupported,
        );
        configure_pointer(&mut out, pointer)?;
        console_wrap(false);
        let mut caps = crate::caps::Caps::detect_with(overrides);
        // A classic console with a CJK font draws ambiguous characters wide;
        // widths everywhere have to count them that way (`crate::width`).
        // Measured, not guessed: the code page said so on paper and a Win10
        // console still drew `○ · ↓` wider than they were counted — every team
        // row three cells too long. What the console does with them is what
        // its cursor does.
        #[cfg(windows)]
        crate::width::set_ambiguous_wide(
            caps.basic_glyphs && ambiguous_drawn_wide().unwrap_or_else(win_console::cjk_codepage),
        );
        let margin = edge_margin(caps);
        // Inside the alternate screen on purpose: a terminal that does not know
        // the queries may echo them, and here the first frame paints over it.
        //
        // A forced theme skips the exchange entirely. It is the escape hatch
        // for a terminal that will not answer (some tmux and ssh setups) — and
        // it costs contrast rather than correctness, because the resolver still
        // measures against whatever background the assumption implies.
        let (palette, _pending) = match theme {
            Some(theme) => (Palette::assumed(theme), None),
            None => measure_palette(&mut caps, mode),
        };
        caps.palette = palette;
        let stderr = take_stderr();
        #[cfg(unix)]
        if let Some(held) = &stderr {
            STDERR_ORIGINAL.store(held.original, std::sync::atomic::Ordering::SeqCst);
        }
        link_pointer::POINTER.configure(link_terminal);
        setup.armed = false;
        Ok(Self {
            herdr: crate::herdr::Herdr::from_env(),
            raw: true,
            state: std::sync::atomic::AtomicU8::new(pointer_state(pointer)),
            grab: std::sync::atomic::AtomicBool::new(mouse),
            wanted: std::sync::atomic::AtomicBool::new(wanted),
            hover: std::sync::atomic::AtomicBool::new(false),
            caps: Mutex::new(caps),
            #[cfg(unix)]
            pending_probe: Mutex::new(_pending),
            painted: LastPainted::default(),
            startup: Mutex::new(None),
            link_hover: Mutex::new(link_pointer::LinkHover::default()),
            #[cfg(target_os = "linux")]
            clipboard: Mutex::new(None),
            #[cfg(target_os = "macos")]
            image_marks: Default::default(),
            away: std::sync::atomic::AtomicBool::new(false),
            stderr,
            margin,
        })
    }

    /// What the terminal was last told its mouse tracker should be.
    fn pointer_mode(&self) -> ansi::Pointer {
        pointer_from_state(self.state.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Put the terminal's mouse tracker where the two intents say it should be.
    ///
    /// The only place the tracker is written. Everything that changes an intent
    /// — the grab, the hover — lands here rather than writing a byte of its own,
    /// which is what keeps the record and the terminal from disagreeing: the
    /// bytes are always the whole target state, and only when it is not already
    /// the state.
    fn refresh_pointer(&self) {
        use std::sync::atomic::Ordering;
        let want = ansi::Pointer::from_intents(
            self.grab.load(Ordering::SeqCst),
            self.hover.load(Ordering::SeqCst) || link_pointer::POINTER.enabled(),
        );
        let had = self.pointer_mode();
        let Some(_) = want.escape_from(had) else {
            return;
        };
        // Recorded but not said while the transcript is up: coming back says
        // the whole state at once.
        if self.away.load(Ordering::SeqCst) {
            self.state.store(pointer_state(want), Ordering::SeqCst);
            return;
        }
        let Some(mut out) = screen_output() else {
            return;
        };
        if configure_pointer(&mut out, want).is_ok() {
            self.state.store(pointer_state(want), Ordering::SeqCst);
        }
    }
}

/// What a panic needs in order to give the screen back.
///
/// A panic hook has no `self`, and by the time unwinding reaches
/// [`Terminal`]'s `Drop` the message has already been printed — into the file
/// stderr was pointed at, which is the one place nobody looks. Four crashes
/// were reported as "the window just blinked" for exactly that reason: the
/// diagnosis existed, in `$TMPDIR/atomcode-tui-<pid>.stderr.log`, and the
/// person saw a restored shell with nothing on it.
///
/// So the screen and stderr are given back *at panic time*, before the message
/// is printed, by a hook that then chains to whatever hook was there. These two
/// are the whole of what it needs, and an atomic swap makes sure the hook and
/// `restore` cannot both do it.
static SCREEN_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether `/raw` has the terminal on its own screen right now. Static for the
/// reason [`SCREEN_HELD`] is: the way out on a panic or a kill has no `self`,
/// and leaving the alternate screen a second time from the ordinary one moves
/// the cursor back to where it was saved — above the transcript, so the shell
/// prompt would be written over it.
static AWAY_FROM_SCREEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(unix)]
static STDERR_ORIGINAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Hold stdout from the ownership check through the last write and flush.
/// A worker can panic while the UI keeps ticking. Restoration takes the same
/// lock, so an in-flight write finishes before the handoff and a later one
/// sees the screen is gone. Stdout is reentrant if its owner panics. The Unix
/// signal handler must stay lock-free.
fn screen_output() -> Option<std::io::StdoutLock<'static>> {
    let out = std::io::stdout().lock();
    SCREEN_HELD
        .load(std::sync::atomic::Ordering::SeqCst)
        .then_some(out)
}

static PANIC_RESTORE: std::sync::Once = std::sync::Once::new();

/// Install the hook before taking stdout. Replacing a hook can wait for an
/// in-progress panic whose hook itself needs stdout.
fn arm_panic_restore() -> std::io::StdoutLock<'static> {
    PANIC_RESTORE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            emergency_restore();
            // Now the message goes to a terminal that can show it.
            previous(info);
        }));
    });
    let out = std::io::stdout().lock();
    SCREEN_HELD.store(true, std::sync::atomic::Ordering::SeqCst);
    out
}

/// Give the screen back, from anywhere, at most once.
///
/// A classic Windows console window — not Windows Terminal (`WT_SESSION`), not
/// a terminal that names itself (`TERM_PROGRAM`: mintty, VS Code). Only there is
/// the console API's colour table the terminal's own: a pseudo-console behind
/// another terminal has a default table, not the scheme on screen.
#[cfg(windows)]
fn classic_console() -> bool {
    std::env::var_os("WT_SESSION").is_none() && std::env::var_os("TERM_PROGRAM").is_none()
}

/// The Win32 half of taking the pointer.
///
/// The escapes ([`ansi::MOUSE_ON`]) are how a terminal is asked for mouse
/// reports, and Windows Terminal (a ConPTY) honours them. A classic console
/// window does not: there the reports are console *input records*, which arrive
/// only once the input mode says so — `ENABLE_MOUSE_INPUT`, with QuickEdit off —
/// and an escape on the output side changes no input mode. So on Win10's
/// conhost the screen never saw a click or a wheel: tool rows did not open,
/// the wheel did not scroll, and a drag was QuickEdit's selection, which copies
/// nothing until Enter. The native mode switch lives in `terminal_modes`:
/// capture flags are restored from the input snapshot without restoring line
/// input/echo while the TUI still owns raw input.
///
/// Every Windows console, not only the classic one: behind Windows Terminal or
/// a ConPTY Git Bash (mintty) the program's console is a pseudo-console, which
/// keeps the `?1002h` this screen writes to itself and asks the real terminal
/// for mouse reports only once this input mode is on — and hands them on as the
/// same input records. Without it Git Bash scrolled its own scrollback on the
/// wheel, past this screen into whatever the shell printed before it. Where
/// standard input is no console at all (an old pipe-based mintty) the mode
/// cannot be set and this does nothing. Not Windows: nothing.
/// Columns at the right edge this screen leaves alone.
///
/// One on a classic Windows console ([`crate::caps::Caps::basic_glyphs`]):
/// Win10's conhost wraps a row the moment its last column is written, `?7l` or
/// not, and on the bottom row a wrap is the whole screen scrolling up a row —
/// every frame, the status line and the team rows stacking up the screen and
/// the composer pushed off it. With the last column never written there is
/// nothing to wrap, whatever the console makes of the widths before it. None
/// anywhere else: the terminals that honour `?7l` lose nothing.
fn edge_margin(caps: crate::caps::Caps) -> u16 {
    u16::from(cfg!(windows) && caps.basic_glyphs && !caps.unicode)
}

/// Whether this console draws East Asian ambiguous characters two cells wide,
/// read off its cursor: `○·` written at the top-left, and the column the
/// cursor stands at after them. `None` when the cursor cannot be read. Inside
/// the alternate screen, before the first frame, which paints over it.
#[cfg(windows)]
fn ambiguous_drawn_wide() -> Option<bool> {
    let mut out = std::io::stdout();
    out.write_all("\x1b[H\u{25CB}\u{00B7}".as_bytes()).ok()?;
    out.flush().ok()?;
    let (col, _) = crossterm::cursor::position().ok()?;
    let _ = out.write_all(b"\x1b[H\x1b[2K");
    let _ = out.flush();
    Some(col > 2)
}

/// The Win32 half of `?7l` / `?7h` ([`win_console::wrap_at_eol`]): off while
/// this screen is up, back when the terminal's own text is.
fn console_wrap(on: bool) {
    #[cfg(windows)]
    win_console::wrap_at_eol(on);
    #[cfg(not(windows))]
    let _ = on;
}

fn console_mouse(on: bool) -> std::io::Result<()> {
    crate::terminal_modes::capture_mouse(on)
}

fn configure_pointer(out: &mut impl Write, pointer: ansi::Pointer) -> std::io::Result<()> {
    crate::terminal_modes::pointer(out, pointer, console_mouse)
}

/// Roll back every fallible initialization step, including writes before Self exists.
struct TerminalSetup {
    armed: bool,
    screen: bool,
}
impl Drop for TerminalSetup {
    fn drop(&mut self) {
        if self.armed {
            if self.screen {
                emergency_restore();
            }
            let _ = crate::terminal_modes::restore_input();
        }
    }
}

/// Both the panic hook and [`Terminal::restore`] call it; whichever gets there
/// first wins the swap and the other does nothing. `MOUSE_OFF` goes out
/// unconditionally — disabling reporting that was never enabled costs a few
/// bytes, and tracking the flag from a global would be one more thing to keep
/// in step for no gain.
pub fn emergency_restore() {
    use std::sync::atomic::Ordering;
    // The CLI also calls this on failures before a terminal has ever opened.
    if !PANIC_RESTORE.is_completed() {
        return;
    }
    let mut out = std::io::stdout().lock();
    if !SCREEN_HELD.swap(false, Ordering::SeqCst) {
        return;
    }
    let _ = link_pointer::POINTER.restore(&mut out);
    let _ = configure_pointer(&mut out, ansi::Pointer::Terminal);
    let _ = out.write_all(ansi::RESTORE_TITLE.as_bytes());
    let _ = out.write_all(crate::program_status::CLEAR.as_bytes());
    // In `/raw` the conversation is on the terminal's own screen and stays
    // there; otherwise the way out the launch's screen needs.
    let leave = if AWAY_FROM_SCREEN.swap(false, Ordering::SeqCst) {
        ansi::LEAVE
            .strip_suffix(ansi::ALT_SCREEN_OFF)
            .unwrap_or(ansi::LEAVE)
            .to_string()
    } else {
        ansi::leave()
    };
    let _ = out.write_all(leave.as_bytes());
    let _ = out.flush();
    console_wrap(true);
    let _ = crossterm::terminal::disable_raw_mode();
    let _ = crate::terminal_modes::restore_input();
    #[cfg(unix)]
    {
        // Keys pressed after the screen stopped reading — during the wait for a
        // turn to stop on the way out, typically — are still queued on the tty,
        // encoded the way the keyboard mode `LEAVE` just turned off asked for.
        // Left there, the shell reads them next: ctrl-d arrives as
        // `ESC[100;5u` and zsh prints `00;5u` at the prompt. They were meant for
        // this screen, so they go with it.
        use std::io::IsTerminal;
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            use std::os::fd::AsRawFd;
            // SAFETY: stdin's descriptor, borrowed for the length of the call.
            unsafe {
                libc::tcflush(stdin.as_raw_fd(), libc::TCIFLUSH);
            }
        }
        let original = STDERR_ORIGINAL.swap(-1, Ordering::SeqCst);
        if original >= 0 {
            // SAFETY: `original` is the descriptor `take_stderr` duplicated and
            // has not been closed — this swap took it, so nobody else will.
            unsafe {
                libc::dup2(original, libc::STDERR_FILENO);
                libc::close(original);
            }
        }
    }
}

/// The signals that take a process out without unwinding it.
///
/// Named here and read by the handler-arming below; the judgement names them
/// again rather than reading this, so dropping one from the list is a red test
/// and not a shorter loop that still passes.
#[cfg(unix)]
const FATAL_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// Give the screen back when the process is **killed** rather than unwound.
///
/// A panic unwinds and `Drop` runs; `SIGTERM` (a `kill`, a supervisor, a
/// shutting-down system), `SIGHUP` (the terminal window closed, the ssh link
/// dropped) and an external `SIGINT` do neither. The kernel takes the process
/// out and what is left behind is a terminal still in raw mode, still on the
/// alternate screen, still reporting mouse movement: a shell a person cannot
/// see themselves type into, and the usual fix is to close the window.
///
/// **Everything in the handler must be async-signal-safe**, which is why it
/// does not call [`emergency_restore`]. That one locks stdout and goes through
/// crossterm; a signal arriving while this process already holds the stdout
/// lock would deadlock *inside* the handler, turning a bad exit into a hung
/// one. `write`, `tcgetattr` and `tcsetattr` are on POSIX's list, and a
/// lock-free atomic is sound to touch. Allocating and formatting are not, so
/// the bytes go out exactly as the constants hold them.
///
/// **The terminal is put back to sane, not to byte-identical.** Restoring what
/// was there would mean stashing a `termios` before raw mode and reading it
/// from the handler; flipping the four flags that matter (`ICANON`/`ECHO`/
/// `ISIG`/`IEXTEN`, plus `ICRNL`/`IXON`/`OPOST`) needs no stashed state and
/// leaves a terminal a person can use. On this path the process is dying
/// anyway; "usable" is the whole of the goal.
#[cfg(unix)]
extern "C" fn on_fatal_signal(sig: libc::c_int) {
    use std::sync::atomic::Ordering;
    // The same one-shot the panic hook and `restore` race for: whoever gets
    // here first gives the screen back, and nobody does it twice.
    if SCREEN_HELD.swap(false, Ordering::SeqCst) {
        let leave = if AWAY_FROM_SCREEN.swap(false, Ordering::SeqCst) {
            ansi::LEAVE
                .strip_suffix(ansi::ALT_SCREEN_OFF)
                .unwrap_or(ansi::LEAVE)
        } else {
            ansi::LEAVE
        };
        // SAFETY: writes of a fixed byte range to fd 1, and a termios round
        // trip on fd 0. All four calls are async-signal-safe; none of them
        // allocates, locks or unwinds.
        unsafe {
            for bytes in [
                link_pointer::POINTER.restore_bytes(),
                ansi::MOUSE_OFF.as_bytes(),
                ansi::RESTORE_TITLE.as_bytes(),
                crate::program_status::CLEAR.as_bytes(),
                ansi::ALT_SCROLL_OFF.as_bytes(),
                leave.as_bytes(),
            ] {
                libc::write(libc::STDOUT_FILENO, bytes.as_ptr().cast(), bytes.len());
            }
            let mut tty: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut tty) == 0 {
                tty.c_lflag |= libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN;
                tty.c_iflag |= libc::ICRNL | libc::IXON;
                tty.c_oflag |= libc::OPOST;
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &tty);
            }
        }
    }
    // The commands still running are in sessions of their own, so neither the
    // terminal nor this process ending would stop them. Signal-safe as well.
    atomcode_capabilities::tools::bash::kill_running_commands();
    // Then die of the signal that was sent, rather than of this handler: put
    // the default disposition back and raise it again. Whatever started this
    // process is owed the truth about how it ended — a `kill` that came back
    // as exit code 0 would be a lie to a supervisor, and to `$?`.
    //
    // SAFETY: both calls are async-signal-safe, and this is the last thing
    // this process does.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// Which signal stops the process group, as the terminal would have on Ctrl+Z
/// had raw mode not taken the key — or `None` when it is not to be stopped.
///
/// `SIGTSTP` while its action is the default. `SIGSTOP` when a handler has
/// claimed it: the handler would swallow it and nothing would stop (oh-my-pi
/// hit exactly that), and `SIGSTOP` cannot be caught. `None` when it is
/// *ignored*: that is whoever started this saying it must not stop — an
/// orphaned group, `setsid`, a terminal's `-e` — where nothing would ever send
/// the `SIGCONT` to wake it, and forcing a stop would hang it for good.
#[cfg(unix)]
fn stop_signal() -> Option<libc::c_int> {
    // SAFETY: reads the current action into a zeroed local.
    let current = unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGTSTP, std::ptr::null(), &mut current) != 0 {
            return Some(libc::SIGTSTP);
        }
        current.sa_sigaction
    };
    match current {
        libc::SIG_DFL => Some(libc::SIGTSTP),
        libc::SIG_IGN => None,
        _ => Some(libc::SIGSTOP),
    }
}

/// Keys pressed while stopped were the shell's, not this screen's.
#[cfg(unix)]
fn drop_typed_while_stopped() {
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        use std::os::fd::AsRawFd;
        // SAFETY: stdin's descriptor, borrowed for the length of the call.
        unsafe {
            libc::tcflush(stdin.as_raw_fd(), libc::TCIFLUSH);
        }
    }
}

/// Install [`on_fatal_signal`] for each of [`FATAL_SIGNALS`], once.
#[cfg(unix)]
fn arm_signal_restore() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a zeroed `sigaction` with a handler and an empty mask is the
        // documented way to install one; the struct is never read again.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_fatal_signal as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            // No `SA_RESTART`: the handler re-raises and the process ends, so
            // there is no interrupted call left to resume.
            for sig in FATAL_SIGNALS {
                libc::sigaction(sig, &action, std::ptr::null_mut());
            }
        }
    });
}

/// Point stderr at a file for as long as this UI owns the screen.
///
/// **The terminal is a physical singleton and this row holds it.** Anything
/// else that writes here — a library's `eprintln!`, a dependency's warning, a
/// panic message from a background task — lands as characters at whatever cell
/// the cursor happens to be on. That was survivable when every frame began with
/// a full-screen erase: the damage lasted 110ms. It is not survivable against a
/// renderer that only repaints rows it believes changed, because from here
/// nothing changed, and the marks stay until something else happens to touch
/// that row. A stray character in the middle of a session is exactly that.
///
/// Nothing is silenced: the output goes to a file, and [`Terminal::restore`]
/// says where when there is anything in it. Losing a diagnostic would be a
/// worse trade than the corruption it prevents.
#[cfg(unix)]
fn take_stderr() -> Option<StderrHeld> {
    use std::os::fd::IntoRawFd;

    let path = std::env::temp_dir().join(format!("atomcode-tui-{}.stderr.log", std::process::id()));
    let file = std::fs::File::create(&path).ok()?;
    // SAFETY: both are open descriptors for the length of these calls; `dup`
    // and `dup2` are the documented way to swap one, and failure is reported
    // rather than assumed away.
    let original = unsafe { libc::dup(libc::STDERR_FILENO) };
    if original < 0 {
        return None;
    }
    let fd = file.into_raw_fd();
    if unsafe { libc::dup2(fd, libc::STDERR_FILENO) } < 0 {
        unsafe { libc::close(fd) };
        unsafe { libc::close(original) };
        return None;
    }
    unsafe { libc::close(fd) };
    Some(StderrHeld { original, path })
}

#[cfg(not(unix))]
fn take_stderr() -> Option<StderrHeld> {
    None
}

/// Say where anything written to stderr went.
///
/// The descriptor itself is put back by [`emergency_restore`], which runs on
/// the panic path too — this half only runs when there is a terminal left to
/// print the note on.
#[cfg(unix)]
fn give_back_stderr(held: &StderrHeld) {
    use std::io::Write;
    match std::fs::metadata(&held.path).map(|m| m.len()) {
        Ok(0) | Err(_) => {
            let _ = std::fs::remove_file(&held.path);
        }
        Ok(n) => {
            let mut err = std::io::stderr();
            let _ = writeln!(
                err,
                "{}",
                pt(PMsg::TuiBytesWentStderrKept {
                    n: &n.to_string(),
                    path: &held.path.display().to_string()
                })
            );
        }
    }
}

#[cfg(not(unix))]
fn give_back_stderr(_held: &StderrHeld) {}

/// A cheap fingerprint of a clipboard picture's pixels: its size, and sixteen
/// evenly spread 128-byte windows of it. Sampling throughout tells apart two
/// same-sized screenshots whose top and bottom chrome match, and keeps a look
/// at a 4K picture to a couple of KB of hashing. `atomcode-tuix`'s, kept.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn pixel_fingerprint(width: usize, height: usize, bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    const SAMPLES: usize = 16;
    const WINDOW: usize = 128;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (width, height, bytes.len()).hash(&mut hasher);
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

// Windows opens clipboard handles with a null owner. Do not let independent
// handles in this process overlap. The captured access violation was inside
// get_vec/memcpy while a paste and the background image probe overlapped.
#[cfg(any(windows, test))]
static WINDOWS_CLIPBOARD_ACCESS: Mutex<()> = Mutex::new(());

#[cfg(any(windows, test))]
fn windows_clipboard_guard() -> std::sync::MutexGuard<'static, ()> {
    WINDOWS_CLIPBOARD_ACCESS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Availability queries never request or decode the clipboard's pixel data.
#[cfg(windows)]
fn windows_clipboard_image_mark() -> Option<u64> {
    let _guard = windows_clipboard_guard();
    let before = clipboard_win::seq_num()?;
    let image_available = clipboard_win::is_format_avail(clipboard_win::formats::CF_DIB)
        || clipboard_win::is_format_avail(clipboard_win::formats::CF_DIBV5)
        || clipboard_win::register_format("PNG")
            .is_some_and(|format| clipboard_win::is_format_avail(format.get()));
    let after = clipboard_win::seq_num()?;
    (image_available && before == after).then_some(u64::from(after.get()))
}

/// Opt-in, synchronous breadcrumbs survive native exceptions that bypass panic hooks.
/// The host/tester supplies the destination; no clipboard contents are recorded.
fn clipboard_diagnostic<T>(stage: &str, operation: impl FnOnce() -> T) -> T {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let Some(path) = std::env::var_os("ATOMCODE_CLIPBOARD_DIAGNOSTICS") else {
        return operation();
    };
    let call = NEXT.fetch_add(1, Ordering::Relaxed);
    let record = |event: &str| {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let line = format!(
                "at={at} pid={} thread={:?} call={call} stage={stage} event={event}\n",
                std::process::id(),
                std::thread::current().id()
            );
            let _ = file.write_all(line.as_bytes());
            let _ = file.sync_data();
        }
    };
    record("begin");
    let result = operation();
    record("end");
    result
}

/// The picture on the clipboard as `(width, height, RGBA8)`, or `None`.
///
/// Through `arboard` first; on Windows, when it cannot decode what is there,
/// through the raw `CF_DIB` — which Windows synthesises from any bitmap on the
/// clipboard. That second road is not an edge case: the Snipping Tool
/// (`Win+Shift+S`) and Qt screenshot tools leave a V5 header with bitfield
/// masks that `arboard` rejects, so without it a screenshot read as "no image"
/// — to the paste and to the hint that offers one alike.
#[cfg(not(target_os = "linux"))]
fn clipboard_rgba_direct() -> Option<(usize, usize, Vec<u8>)> {
    #[cfg(windows)]
    let _guard = windows_clipboard_guard();
    let from_arboard = clipboard_diagnostic("arboard_open", system_clipboard::Clipboard::new)
        .ok()
        .and_then(|mut clipboard| {
            let image = clipboard_diagnostic("arboard_get_image", || clipboard.get_image()).ok();
            clipboard_diagnostic("arboard_drop", || drop(clipboard));
            image
        })
        .map(|img| (img.width, img.height, img.bytes.into_owned()));
    #[cfg(windows)]
    {
        from_arboard.or_else(|| {
            let dib = clipboard_diagnostic("read_cf_dib", read_raw_cf_dib)?;
            let (w, h, rgba) = clipboard_diagnostic("decode_cf_dib", || {
                atomcode_capabilities::image_normalize::dib_to_rgba(&dib)
            })?;
            Some((w as usize, h as usize, rgba))
        })
    }
    #[cfg(not(windows))]
    {
        from_arboard
    }
}

#[cfg(not(target_os = "android"))]
use arboard as system_clipboard;

/// `arboard` has no Android backend. Termux reaches its clipboard only through
/// `termux-clipboard-get`/`-set` (the Termux:API add-on), so here the platform
/// clipboard is always unavailable: copying falls through to the helper
/// commands below, and pasting is the terminal's own.
#[cfg(target_os = "android")]
mod system_clipboard {
    #[derive(Debug)]
    pub struct Error;

    pub struct ImageData {
        pub width: usize,
        pub height: usize,
        pub bytes: std::borrow::Cow<'static, [u8]>,
    }

    pub struct Clipboard;

    impl Clipboard {
        pub fn new() -> Result<Self, Error> {
            Err(Error)
        }
        pub fn get_text(&mut self) -> Result<String, Error> {
            Err(Error)
        }
        pub fn get_image(&mut self) -> Result<ImageData, Error> {
            Err(Error)
        }
    }
}

/// macOS AppKit clipboard calls have crashed inside `NSPasteboard` when made
/// from Tokio/blocking workers (EXC_BAD_ACCESS, before Rust can unwind). Keep
/// them in a tiny re-exec child: its `main` is the real OS main thread, and a
/// native crash makes this read return `None` instead of taking down the TUI.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const CLIPBOARD_HELPER_ENV: &str = "ATOMCODE_INTERNAL_CLIPBOARD_HELPER";

/// How long a clipboard read may take before its owner is taken as not
/// answering.
///
/// A promised pasteboard type is produced by the app that owns the clipboard
/// when someone reads it, and `NSPasteboard` waits for that app with no limit
/// of its own. An owner that is busy (a voice input app mid-recognition, a hung
/// app) held the helper — and with it the screen's loop, which reads on Ctrl+V
/// and paste — until the whole program was killed: no key, no click, not even
/// Ctrl+C got through. A healthy read, a large screenshot included, finishes
/// well inside these.
#[cfg(target_os = "macos")]
const CLIPBOARD_TEXT_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(target_os = "macos")]
const CLIPBOARD_IMAGE_LIMIT: std::time::Duration = std::time::Duration::from_secs(4);

/// After a read ran out of time the clipboard is left alone for this long.
///
/// The owner that did not answer one read will not answer the next either:
/// Ctrl+V's text fallback right after its picture read, a second Ctrl+V, the
/// background look on every few keystrokes. Without the pause each of those
/// waited out its own limit, and the looks left a stuck child behind every time.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
const CLIPBOARD_STALL_PAUSE: std::time::Duration = std::time::Duration::from_secs(10);

/// When a clipboard read last ran out of time, for [`CLIPBOARD_STALL_PAUSE`].
#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Default)]
pub(crate) struct StallGate(Mutex<Option<std::time::Instant>>);

#[cfg(any(target_os = "macos", target_os = "linux", test))]
impl StallGate {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(None))
    }
    pub(crate) fn trip(&self, now: std::time::Instant) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(now);
    }
    pub(crate) fn holding(&self, now: std::time::Instant) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some_and(|at| now.saturating_duration_since(at) < CLIPBOARD_STALL_PAUSE)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
static CLIPBOARD_STALL: StallGate = StallGate::new();

#[cfg(any(target_os = "macos", target_os = "linux", all(test, unix)))]
#[derive(Debug, PartialEq, Eq)]
enum ChildRead {
    Done(Vec<u8>),
    Failed,
    TimedOut,
}

/// Stop a clipboard child and everything it started.
///
/// A helper that leads its own group (`process_group(0)`) has its group
/// killed, so a window or MIME probe it started dies with it: a leftover
/// `wl-paste` window would keep grabbing the clipboard the next read is
/// about to ask for. Where the child is no group leader this reaches no one,
/// and the kill below still stops the child itself.
#[cfg(any(target_os = "macos", target_os = "linux", all(test, unix)))]
fn stop_clipboard_child(child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `command` for its stdout, giving up — and killing it — after `limit`.
///
/// Stdout is drained on its own thread so a large picture cannot fill the pipe
/// and stall the child against a reader that is only watching the clock.
#[cfg(any(target_os = "macos", target_os = "linux", all(test, unix)))]
fn read_child_with_limit(
    mut command: std::process::Command,
    limit: std::time::Duration,
) -> ChildRead {
    use std::io::Read as _;
    use std::process::Stdio;
    let deadline = std::time::Instant::now() + limit;
    let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return ChildRead::Failed;
    };
    let Some(mut stdout) = child.stdout.take() else {
        stop_clipboard_child(&mut child);
        return ChildRead::Failed;
    };
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = sent.send(stdout.read_to_end(&mut bytes).map(|_| bytes));
    });
    let give_up = |mut child: std::process::Child| {
        stop_clipboard_child(&mut child);
        ChildRead::TimedOut
    };
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    let bytes = match received.recv_timeout(left) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            stop_clipboard_child(&mut child);
            return ChildRead::Failed;
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return give_up(child),
    };
    // Stdout closed; the exit follows at once from a well-behaved child, and
    // one that lingers past the deadline is not waited for either.
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return ChildRead::Done(bytes),
            Ok(Some(_)) | Err(_) => return ChildRead::Failed,
            Ok(None) if std::time::Instant::now() >= deadline => return give_up(child),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_clipboard_helper(kind: &str, limit: std::time::Duration) -> Option<Vec<u8>> {
    if CLIPBOARD_STALL.holding(std::time::Instant::now()) {
        return None;
    }
    let mut command = std::process::Command::new(std::env::current_exe().ok()?);
    command.env(CLIPBOARD_HELPER_ENV, kind);
    match read_child_with_limit(command, limit) {
        ChildRead::Done(bytes) => Some(bytes),
        ChildRead::Failed => None,
        ChildRead::TimedOut => {
            tracing::warn!(
                kind,
                ?limit,
                "clipboard owner did not answer; read abandoned"
            );
            CLIPBOARD_STALL.trip(std::time::Instant::now());
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn decode_clipboard_rgba(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    const HEADER: usize = 16;
    let width = usize::try_from(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?)).ok()?;
    let height =
        usize::try_from(u64::from_le_bytes(bytes.get(8..HEADER)?.try_into().ok()?)).ok()?;
    let pixels = width.checked_mul(height)?.checked_mul(4)?;
    (pixels == bytes.len().checked_sub(HEADER)?).then(|| (width, height, bytes[HEADER..].to_vec()))
}

#[cfg(not(target_os = "linux"))]
fn clipboard_rgba() -> Option<(usize, usize, Vec<u8>)> {
    #[cfg(target_os = "macos")]
    {
        return decode_clipboard_rgba(&macos_clipboard_helper("image", CLIPBOARD_IMAGE_LIMIT)?);
    }
    #[cfg(not(target_os = "macos"))]
    {
        clipboard_rgba_direct()
    }
}

/// A PNG or JPEG the pasteboard already holds, decoded, or `None` to let
/// `arboard` read it.
///
/// `arboard` always asks for TIFF, even when the owner has the original PNG or
/// JPEG on offer, and a lazy owner then renders a large TIFF just for this read
/// — the slow read that runs into [`CLIPBOARD_IMAGE_LIMIT`]. PNG is taken from
/// any item, lossless being worth reaching past the owner's order for; JPEG only
/// where the owner lists it before TIFF. Runs in the clipboard child only.
#[cfg(target_os = "macos")]
fn native_clipboard_rgba() -> Option<(usize, usize, Vec<u8>)> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem};
    use objc2_foundation::{ns_string, NSString};

    fn decode(
        item: &NSPasteboardItem,
        ty: &NSString,
        format: image::ImageFormat,
    ) -> Option<(usize, usize, Vec<u8>)> {
        let bytes = item.dataForType(ty)?.to_vec();
        let mut decoder = image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
            .into_decoder()
            .ok()?;
        let orientation = image::ImageDecoder::orientation(&mut decoder).ok();
        let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
        if let Some(orientation) = orientation {
            picture.apply_orientation(orientation);
        }
        let rgba = picture.into_rgba8();
        let (width, height) = (rgba.width() as usize, rgba.height() as usize);
        Some((width, height, rgba.into_raw()))
    }

    objc2::rc::autoreleasepool(|_| {
        let items = NSPasteboard::generalPasteboard().pasteboardItems()?;
        let png = ns_string!("public.png");
        for item in &items {
            let types = item.types();
            if types.containsObject(png) {
                if let Some(found) = decode(&item, png, image::ImageFormat::Png) {
                    return Some(found);
                }
            }
            for ty in &types {
                if *ty == *ns_string!("public.tiff") {
                    return None;
                }
                if *ty == *ns_string!("public.jpeg") {
                    if let Some(found) = decode(&item, &ty, image::ImageFormat::Jpeg) {
                        return Some(found);
                    }
                }
            }
        }
        None
    })
}

/// Run the private macOS clipboard child before the CLI creates its helper
/// thread or Tokio runtime. Returns `true` when this process was the helper and
/// the normal product startup must stop.
#[cfg(target_os = "macos")]
pub fn run_clipboard_helper_if_requested() -> bool {
    use std::io::Write as _;

    let Ok(kind) = std::env::var(CLIPBOARD_HELPER_ENV) else {
        return false;
    };
    let result = match kind.as_str() {
        "image-mark" => clipboard_mac::serve().ok(),
        "image" => clipboard_diagnostic("native_image", native_clipboard_rgba)
            .or_else(clipboard_rgba_direct)
            .and_then(|(width, height, rgba)| {
                let width = u64::try_from(width).ok()?;
                let height = u64::try_from(height).ok()?;
                let mut out = std::io::stdout().lock();
                out.write_all(&width.to_le_bytes()).ok()?;
                out.write_all(&height.to_le_bytes()).ok()?;
                out.write_all(&rgba).ok()?;
                Some(())
            }),
        "text" => system_clipboard::Clipboard::new()
            .ok()
            .and_then(|mut clipboard| clipboard.get_text().ok())
            .and_then(|text| std::io::stdout().lock().write_all(text.as_bytes()).ok()),
        _ => None,
    };
    if result.is_none() {
        std::process::exit(1);
    }
    true
}

/// Run the private Linux clipboard child before the CLI creates its helper
/// thread or Tokio runtime. Returns `true` when this process was the helper and
/// the normal product startup must stop.
///
/// The same shape as the macOS one: the child reads the clipboard, and a
/// non-zero exit says the clipboard could not be read — which is how the
/// parent tells "no picture" from "nobody answered".
#[cfg(target_os = "linux")]
pub fn run_clipboard_helper_if_requested() -> bool {
    let Ok(kind) = std::env::var(CLIPBOARD_HELPER_ENV) else {
        return false;
    };
    if matches!(
        clipboard_unix::serve(kind.as_str()),
        clipboard_unix::Served::Unreadable
    ) {
        std::process::exit(1);
    }
    true
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn run_clipboard_helper_if_requested() -> bool {
    false
}

/// The raw `CF_DIB` bytes on the Windows clipboard, when there is any bitmap.
#[cfg(windows)]
// Caller holds WINDOWS_CLIPBOARD_ACCESS across both arboard and this fallback.
fn read_raw_cf_dib() -> Option<Vec<u8>> {
    let clip = clipboard_win::Clipboard::new_attempts(10).ok()?;
    let mut dib = Vec::new();
    clipboard_win::raw::get_vec(clipboard_win::formats::CF_DIB, &mut dib).ok()?;
    drop(clip);
    (!dib.is_empty()).then_some(dib)
}

/// Read an image off the system clipboard, encoded the way providers want it.
///
/// The clipboard supplies RGBA pixels. Normalize them before encoding so a
/// large screenshot only needs to be encoded at the size we actually send.
///
/// Deliberately only the raw-bytes tier. A clipboard carrying a *path* to an
/// image (Finder's ⌘C on a file) is a different fact, not a different image,
/// and reading it here would mean a picture that the composer says it has and
/// the filesystem disagreed with by the time it is sent.
fn read_clipboard_image() -> Option<atomcode_kernel::message::ImageContent> {
    use base64::Engine as _;

    // On Linux the clipboard is read in a child: the reading waits on an
    // owner that may never answer, and it decodes a picture that may be
    // large, and neither belongs on the thread that draws the screen.
    #[cfg(target_os = "linux")]
    {
        let picture = clipboard_unix::read_picture()?;
        return Some(atomcode_kernel::message::ImageContent {
            media_type: picture.media_type,
            data: base64::engine::general_purpose::STANDARD.encode(picture.data),
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (width, height, rgba) = clipboard_rgba()?;
        let (media_type, bytes) = clipboard_diagnostic("normalize_image", || {
            atomcode_capabilities::image_normalize::encode_clipboard_rgba(width, height, rgba)
        })?;
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        Some(atomcode_kernel::message::ImageContent { media_type, data })
    }
}

/// Read text off the system clipboard.
///
/// The counterpart of [`read_clipboard_image`], and the same seam: the one
/// layer that may touch the terminal is the one that owns `arboard`. Empty text
/// is reported as `None`, because "the clipboard holds an empty string" and
/// "the clipboard holds no text" are the same thing to everyone above this
/// line, and collapsing them here means no caller has to decide what to say
/// about a paste of nothing.
fn read_clipboard_text() -> Option<String> {
    #[cfg(windows)]
    let _guard = windows_clipboard_guard();
    #[cfg(target_os = "macos")]
    {
        let bytes = macos_clipboard_helper("text", CLIPBOARD_TEXT_LIMIT)?;
        let text = String::from_utf8(bytes).ok()?;
        return (!text.is_empty()).then_some(text);
    }
    // Linux reads its text through the clipboard child as well: the direct
    // read waits for the owner, and that wait is up to four seconds on the
    // thread that draws the screen.
    #[cfg(target_os = "linux")]
    {
        return clipboard_unix::read_text();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let mut clipboard = system_clipboard::Clipboard::new().ok()?;
        let text = clipboard.get_text().ok()?;
        (!text.is_empty()).then_some(text)
    }
}

/// Hand the text to whatever this machine uses for a clipboard. `true` when one
/// of them took it — which is the only part of a copy that can be confirmed.
///
/// Never over ssh — the caller has decided that already: the helper would put
/// it on the *server's* clipboard, which is not the one anybody is looking at.
/// There OSC 52 is the only thing that can work, and it is already on its way
/// — and nothing can be confirmed.
fn local_clipboard(text: &str) -> bool {
    #[cfg(windows)]
    let _guard = windows_clipboard_guard();
    // Windows: the clipboard API itself, in UTF-16. `clip.exe` reads its input
    // in the system's ANSI code page, so Chinese piped to it as UTF-8 arrived
    // garbled; it stays as the fallback.
    #[cfg(windows)]
    if system_clipboard::Clipboard::new()
        .and_then(|mut board| board.set_text(text.to_string()))
        .is_ok()
    {
        return true;
    }
    let helpers: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(windows) {
        &[("clip", &[])]
    } else if cfg!(target_os = "android") {
        // Termux, with the Termux:API add-on installed.
        &[("termux-clipboard-set", &[])]
    } else {
        &[
            ("wl-copy", &["--type", "text/plain;charset=utf-8"]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };
    for (bin, args) in helpers {
        if clipboard_helper(bin, args, text) {
            return true;
        }
    }
    false
}

fn clipboard_helper(bin: &str, args: &[&str], text: &str) -> bool {
    clipboard_helper_with_timeout(bin, args, text, std::time::Duration::from_secs(2))
}

fn clipboard_helper_with_timeout(
    bin: &str,
    args: &[&str],
    text: &str,
    timeout: std::time::Duration,
) -> bool {
    use std::io::{Seek, SeekFrom};
    use std::process::{Command, Stdio};
    // A helper may never read its input. A file avoids a blocking pipe write
    // before we can enforce the process deadline. tempfile unlinks it on Unix.
    let Ok(mut input) = tempfile::tempfile() else {
        return false;
    };
    if input.write_all(text.as_bytes()).is_err() || input.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut command = Command::new(bin);
    command
        .args(args)
        .stdin(Stdio::from(input))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                // Also stop a Unix helper's MIME probe or popup child, so a
                // timed-out attempt cannot overwrite a later clipboard copy.
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

// ---- what colour is the terminal? ---------------------------------------

/// What the terminal answered, and what every role resolves to on it.
///
/// The half of the fix that is not code: a palette chosen by measurement is
/// only trustworthy if the measurement can be seen. When something still looks
/// wrong, this says whether the terminal answered at all, what it said, and
/// which roles are running below their contrast floor — instead of leaving
/// "still can't read it" as the only available bug report.
///
/// `theme` is what the screen would be told (see [`crate::theme::forced`]):
/// with one, the screen never asks the terminal, so neither does the report —
/// it shows the palette actually in force, not one the screen would not use.
pub fn probe_report(theme: Option<Theme>) -> String {
    use std::fmt::Write as _;

    let mut caps = crate::caps::Caps::detect();
    let (palette, pending) = match theme {
        Some(theme) => (Palette::assumed(theme), None),
        None => {
            // Only Unix sends queries and needs raw input. Windows reads the
            // console palette directly: raw-mode APIs can touch a hidden
            // console even when the visible terminal is connected by pipes.
            #[cfg(unix)]
            enable_vt_output();
            measure_palette(&mut caps, ProbeMode::Provisional)
        }
    };
    caps.palette = palette;

    let hex = |(r, g, b): Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    let mut out = String::new();
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "(unset)".into());
    let _ = writeln!(out, "terminal");
    let _ = writeln!(
        out,
        "  TERM={}  TERM_PROGRAM={}  COLORTERM={}  COLORFGBG={}",
        env("TERM"),
        env("TERM_PROGRAM"),
        env("COLORTERM"),
        env("COLORFGBG")
    );
    let _ = writeln!(
        out,
        "  colours: {:?}   unicode: {}   graphics: {:?}",
        caps.colors, caps.unicode, caps.graphics
    );
    if pending.is_some() {
        let _ = writeln!(
            out,
            "  Initial results only. Replies may still arrive. The interactive screen keeps listening for up to 200 ms from the query."
        );
    }
    #[cfg(windows)]
    {
        for line in win_console::diagnostics() {
            let _ = writeln!(out, "{line}");
        }
        if win_console::has_console_io() {
            let _ = writeln!(
                out,
                "  Windows terminal size: {:?}",
                crossterm::terminal::size()
            );
        } else {
            let _ = writeln!(out, "  Windows terminal size: unavailable (standard handles are not console input/output)");
            let _ = writeln!(out, "  Interactive mode: unsupported pipes; use winpty atomcode.exe or Windows Terminal");
        }
        let legacy = std::env::var("CYGWIN")
            .is_ok_and(|v| v.split_whitespace().any(|flag| flag == "disable_pcon"));
        let _ = writeln!(out, "  CYGWIN disable_pcon: {legacy}");
    }
    let bg = palette.background();
    let _ = writeln!(
        out,
        "  background: {} ({})   leaning: {:?}",
        hex(bg),
        if palette.background_measured() {
            "answered by the terminal"
        } else if theme.is_some() {
            "set by ATOMCODE_THEME, --theme or [ui] theme — the terminal was not asked"
        } else {
            "assumed — the terminal did not answer before this report"
        },
        palette.theme()
    );
    // The other measured end. `Muted` is derived from it, so a terminal that
    // does not answer for its foreground gets a muted that fell back to a slot
    // table — which is a fact the report has to state, not hide.
    let _ = writeln!(
        out,
        "  foreground: {}",
        match palette.foreground() {
            Some(fg) => format!("{} (answered by the terminal)", hex(fg)),
            None if theme.is_some() => "assumed — the terminal was not asked".to_string(),
            None => "assumed — the terminal did not answer before this report".to_string(),
        }
    );
    let _ = writeln!(
        out,
        "  slots answered: {}/16{}",
        palette.measured(),
        if palette.measured() == 0 {
            "  (falling back to xterm's values)"
        } else {
            ""
        }
    );
    for row in 0..2 {
        let _ = write!(out, "   ");
        for n in row * 8..row * 8 + 8 {
            let _ = write!(out, " {n:>2} {}", hex(palette.slot(n as u8)));
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "\nroles");
    // The palette explains itself: taking a resolved colour apart would mean
    // naming `Color::Ansi` here, which is the one thing the layering gate
    // forbids outside it — and a diagnostic is no reason to bypass it.
    for line in crate::theme::explain(caps) {
        let _ = writeln!(out, "{line}");
    }
    out
}

/// Keep the existing conservative opt-out for Orca's colour probing.
/// An explicit theme bypasses probing regardless of the terminal program.
#[cfg(any(unix, test))]
fn probes_colours(term_program: Option<&str>) -> bool {
    !term_program.is_some_and(|program| program.eq_ignore_ascii_case("orca"))
}

/// Ask the terminal what colours it actually renders.
///
/// OSC 11 supplies the background, OSC 10 the foreground, and OSC 4 each of
/// the sixteen slots. What comes back is what the resolver measures against, so
/// a terminal that answers fully gets a palette chosen for *its* colours rather
/// than for a guess about which of two families it belongs to.
///
/// Anything unanswered falls back in order: `COLORFGBG` for the background —
/// a hint, not an answer, since it is set once and survives a theme change —
/// then a dark assumption. A missing slot falls back to xterm's value for it.
/// None of that is a failure mode: the resolver checks whatever it is given, so
/// a wrong assumption costs contrast, not correctness.
fn measure_palette(
    caps: &mut crate::caps::Caps,
    _mode: ProbeMode,
) -> (Palette, Option<PendingProbe>) {
    #[cfg(unix)]
    let ((bg, fg, slots), pending) = query_terminal(caps, _mode);
    #[cfg(not(unix))]
    let ((bg, fg, slots), pending) = (query_terminal(caps), None);
    (
        palette_from_colours(bg, fg, slots, colorfgbg_theme),
        pending,
    )
}

#[cfg(unix)]
type PendingProbe = crossterm::event::PendingCapabilities;
#[cfg(not(unix))]
type PendingProbe = ();

fn palette_from_colours(
    bg: Option<Rgb>,
    fg: Option<Rgb>,
    slots: Vec<(u8, Rgb)>,
    fallback: impl FnOnce() -> Option<Theme>,
) -> Palette {
    let theme = bg
        .map(|rgb| {
            if crate::theme::luminance(rgb) > 0.18 {
                Theme::Light
            } else {
                Theme::Dark
            }
        })
        .or_else(fallback)
        .unwrap_or(Theme::Dark);
    let mut p = Palette::assumed(theme);
    if let Some(rgb) = bg {
        p = p.with_background(rgb);
    }
    if let Some(rgb) = fg {
        p = p.with_foreground(rgb);
    }
    for (n, rgb) in slots {
        p = p.with_slot(n, rgb);
    }
    p
}

/// `COLORFGBG` is `fg;bg` or `fg;<something>;bg`. The last field is the
/// background, as an ANSI slot.
fn colorfgbg_theme() -> Option<Theme> {
    theme_from_colorfgbg(&std::env::var("COLORFGBG").ok()?)
}

fn theme_from_colorfgbg(raw: &str) -> Option<Theme> {
    let bg: u8 = raw.rsplit(';').next()?.trim().parse().ok()?;
    // 7 (white) and 15 (bright white) are the light ones; 8 is bright black.
    Some(if bg == 7 || (9..=15).contains(&bg) {
        Theme::Light
    } else {
        Theme::Dark
    })
}

/// Ask crossterm's shared input reader for background, foreground and slots.
/// Replies are parsed by that reader, including those arriving after timeout;
/// this layer never reads OSC bytes directly or relies on DA1 reply ordering.
#[cfg(unix)]
fn query_terminal(
    caps: &mut crate::caps::Caps,
    mode: ProbeMode,
) -> (
    (Option<Rgb>, Option<Rgb>, Vec<(u8, Rgb)>),
    Option<PendingProbe>,
) {
    use std::time::Duration;
    if !probes_colours(std::env::var("TERM_PROGRAM").ok().as_deref()) {
        return Default::default();
    }
    // The live screen already owns raw mode. A standalone measurement
    // borrows it only when actually querying, and restores it on every exit.
    struct RestoreRaw;
    impl Drop for RestoreRaw {
        fn drop(&mut self) {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
    let _restore = (!crossterm::terminal::is_raw_mode_enabled().unwrap_or(true)
        && crossterm::terminal::enable_raw_mode().is_ok())
    .then(|| RestoreRaw);
    let probe = caps.graphics == crate::caps::Graphics::None && crate::caps::probe_kitty_graphics();
    let total = Duration::from_millis(200);
    let env = crate::caps::terminal_env();
    let initial = if matches!(mode, ProbeMode::Complete)
        || env.multiplexed
        || env.term.starts_with("screen")
        || env.term.starts_with("tmux")
        || crate::caps::remote_session()
    {
        total
    } else {
        Duration::from_millis(65)
    };
    let (colors, kitty, pending) =
        crossterm::event::query_terminal_capabilities_with_idle_timeout(total, initial, probe)
            .unwrap_or_default();
    if probe && kitty {
        caps.graphics = crate::caps::Graphics::Kitty;
    }
    (terminal_colours(colors), pending)
}

/// Map parsed OSC kinds to palette inputs; unanswered colours stay absent.
#[cfg(any(unix, test))]
fn terminal_colours(
    colors: impl IntoIterator<Item = (u8, Option<u8>, Rgb)>,
) -> (Option<Rgb>, Option<Rgb>, Vec<(u8, Rgb)>) {
    let mut bg = None;
    let mut fg = None;
    let mut slots = Vec::new();
    for (kind, slot, rgb) in colors {
        match (kind, slot) {
            (11, None) => bg = Some(rgb),
            (10, None) => fg = Some(rgb),
            (4, Some(n)) if n < 16 => slots.push((n, rgb)),
            _ => {}
        }
    }
    (bg, fg, slots)
}

#[cfg(not(unix))]
fn query_terminal(_caps: &mut crate::caps::Caps) -> (Option<Rgb>, Option<Rgb>, Vec<(u8, Rgb)>) {
    // No tty descriptor to read a reply from. A classic Windows console
    // answers through its own API instead (`win_console::colours`); Windows
    // Terminal does not — what that API reports there is the pseudo-console's
    // default table, not the scheme on screen — so it stays assumed.
    #[cfg(windows)]
    if classic_console() {
        if let Some((attributes, table)) = win_console::colours() {
            let (bg, fg, slots) = console_palette(attributes, &table);
            return (Some(bg), Some(fg), slots);
        }
    }
    (None, None, Vec::new())
}

/// A console's colours as the palette takes them: its background and text
/// colour (the current attributes' two indices), and its sixteen slots.
///
/// The console's colour table is in its own order — blue is index 1, red is 4 —
/// and ANSI's swaps the two (`ESC[31m` is red), so each index has bits 0 and 2
/// exchanged on the way. `table` entries are `COLORREF`s, `0x00BBGGRR`.
///
/// Why it matters: PowerShell's console is not black. Its background is a slot
/// remapped to navy (`#012456`), and grey metadata balanced for black — the
/// assumption when nothing is measured — fell to about 3.4:1 there.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn console_palette(attributes: u16, table: &[u32; 16]) -> (Rgb, Rgb, Vec<(u8, Rgb)>) {
    let rgb = |c: u32| {
        (
            (c & 0xff) as u8,
            ((c >> 8) & 0xff) as u8,
            ((c >> 16) & 0xff) as u8,
        )
    };
    let ansi = |i: usize| ((i & 0b1010) | ((i & 1) << 2) | ((i >> 2) & 1)) as u8;
    let fg = rgb(table[(attributes & 0xf) as usize]);
    let bg = rgb(table[((attributes >> 4) & 0xf) as usize]);
    let slots = (0..16).map(|i| (ansi(i), rgb(table[i]))).collect();
    (bg, fg, slots)
}

/// The last frame that reached the terminal, so an unchanged screen is not
/// repainted.
///
/// The animation rows ask to be woken about nine times a second so a spinner
/// has frames to show. Nothing else on the screen moves at that rate, and an
/// idle screen does not move at all — but every one of those wake-ups used to
/// arrive at the terminal as a full erase and a full redraw, whether or not a
/// single cell had changed. That is a screen that never settles.
#[derive(Debug, Default)]
pub struct LastPainted(Mutex<Option<ansi::Lines>>);

impl LastPainted {
    /// Forget what was painted, so the next frame is drawn in full. For after
    /// anything that may have written over the screen behind our back.
    pub fn forget(&self) {
        *self.0.lock().expect("last frame poisoned") = None;
    }
}

fn write_frame_patch(
    out: &mut impl std::io::Write,
    patch: &str,
    startup: &Mutex<Option<(std::time::Instant, std::time::Instant)>>,
) -> std::io::Result<Option<(std::time::Duration, std::time::Duration)>> {
    if patch.is_empty() {
        return Ok(None);
    }
    out.write_all(patch.as_bytes())?;
    out.flush()?;
    let now = std::time::Instant::now();
    Ok(startup
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .map(|(process, ui)| {
            (
                now.saturating_duration_since(process),
                now.saturating_duration_since(ui),
            )
        }))
}

impl Surface for Terminal {
    fn time_first_frame(&self, process: std::time::Instant, ui: std::time::Instant) {
        *self.startup.lock().unwrap_or_else(|e| e.into_inner()) = Some((process, ui));
    }
    fn describe(&self) -> String {
        "the terminal, full screen".into()
    }
    fn size(&self) -> (u16, u16) {
        let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
        (w.saturating_sub(self.margin).max(1), h)
    }
    fn present(&self, frame: &Frame) {
        if self.showing_transcript() {
            return;
        }
        if ensure_console_utf8() {
            self.painted.forget();
        }
        let link_feedback = link_pointer::POINTER.enabled() && self.mouse();
        let underlined = link_feedback
            .then(|| {
                let mut hover = self.link_hover.lock().expect("link hover poisoned");
                hover.paint(frame);
                hover.underline(frame)
            })
            .flatten();
        let patch = self.patch(underlined.as_ref().unwrap_or(frame));
        let Some(mut out) = screen_output() else {
            return;
        };
        let written = write_frame_patch(&mut out, &patch, &self.startup);
        if link_feedback {
            let hover = self.link_hover.lock().expect("link hover poisoned");
            if !patch.is_empty() {
                let _ =
                    link_pointer::POINTER.update_after_terminal_write(&mut out, hover.over_link());
            } else {
                let _ = link_pointer::POINTER.update(&mut out, hover.over_link());
            }
        }
        drop(out);
        match written {
            Ok(Some((total, ui))) => {
                tracing::info!(target: "atomcode_tui::startup", stage = "first_frame",
                    total_ms = total.as_millis() as u64, ui_ms = ui.as_millis() as u64,
                    "first TUI frame flushed to terminal");
            }
            // The diff was recorded before the write. Retry a full frame after a
            // failed write/flush rather than treating missing bytes as painted.
            Err(_) => self.painted.forget(),
            Ok(None) => {}
        }
    }
    fn observe_input(&self, input: &Input) {
        self.observe_input_with_repaint(input);
    }
    fn observe_input_with_repaint(&self, input: &Input) -> bool {
        if !link_pointer::POINTER.enabled() || !self.mouse() || self.showing_transcript() {
            return false;
        }
        if !matches!(
            input,
            Input::Mouse(..) | Input::Focus(false) | Input::Resize(..)
        ) {
            return false;
        }
        let Some(mut out) = screen_output() else {
            return false;
        };
        let mut hover = self.link_hover.lock().expect("link hover poisoned");
        let changed = hover.observe(input);
        if matches!(input, Input::Focus(false) | Input::Resize(..)) {
            let _ = link_pointer::POINTER.restore(&mut out);
        } else if matches!(input, Input::Mouse(Click::Hover, ..)) {
            let _ = link_pointer::POINTER.update_after_motion(&mut out, hover.over_link());
        } else {
            let _ = link_pointer::POINTER.update(&mut out, hover.over_link());
        }
        changed
    }
    fn caps(&self) -> crate::caps::Caps {
        *self.caps.lock().unwrap_or_else(|e| e.into_inner())
    }
    #[cfg(unix)]
    fn probe_deadline(&self) -> Option<std::time::Instant> {
        self.pending_probe
            .lock()
            .ok()?
            .as_ref()
            .map(PendingProbe::deadline)
    }
    #[cfg(unix)]
    fn finish_probe(&self) -> bool {
        let Some(pending) = self
            .pending_probe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return false;
        };
        let (colors, kitty) = pending.finish();
        if colors.is_empty() && !kitty {
            return false;
        }
        let mut caps = self.caps();
        if kitty {
            caps.graphics = crate::caps::Graphics::Kitty;
        }
        if !colors.is_empty() {
            let (bg, fg, slots) = terminal_colours(colors);
            caps.palette = palette_from_colours(bg, fg, slots, colorfgbg_theme);
        }
        *self.caps.lock().unwrap_or_else(|e| e.into_inner()) = caps;
        self.painted.forget();
        true
    }
    fn set_mouse(&self, on: bool) {
        use std::sync::atomic::Ordering;
        // Apply the same capability/tmux gate as startup and explicit Ctrl+G,
        // including settings refreshes that call the surface directly.
        self.wanted.store(on, Ordering::SeqCst);
        let on = on && crate::caps::mouse_reported();
        if self.grab.swap(on, Ordering::SeqCst) == on {
            return;
        }
        // Handing it back mid-hover must not leave the terminal reporting every
        // cell the pointer crosses — and the record has to say what the terminal
        // was told, so the hover *intent* goes with it rather than only the
        // state derived from it.
        if !on {
            self.hover.store(false, Ordering::SeqCst);
            self.link_hover.lock().expect("link hover poisoned").clear();
            if let Some(mut out) = screen_output() {
                let _ = link_pointer::POINTER.restore(&mut out);
            }
        }
        self.refresh_pointer();
    }
    fn mouse(&self) -> bool {
        self.grab.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn recheck_mouse(&self) -> bool {
        let before = self.mouse();
        self.set_mouse(self.wanted.load(std::sync::atomic::Ordering::SeqCst));
        self.mouse() != before
    }
    /// Turn free motion on or off.
    ///
    /// Only when the mouse is ours: reporting motion with the pointer handed
    /// back would be asking for events nothing here owns, and asking for them
    /// while a person is selecting text with the terminal's own gesture is
    /// exactly the packet-per-cell cost the switch exists to avoid. That
    /// conjunction is `Pointer::from_intents` rather than an `&&` here, so this
    /// side cannot ask for a state the terminal does not have.
    fn set_motion(&self, on: bool) {
        use std::sync::atomic::Ordering;
        if self.hover.swap(on, Ordering::SeqCst) == on {
            return;
        }
        self.refresh_pointer();
    }
    fn reports_every_move(&self) -> bool {
        cfg!(windows)
    }
    fn motion(&self) -> bool {
        self.pointer_mode() == ansi::Pointer::ButtonsAndHover
    }
    /// Forwards to the inherent method by name rather than through `self.`,
    /// which would resolve back to itself: an inherent `pointer_mode` shadows a
    /// trait one, so `self.pointer_mode()` here means the inherent method — but
    /// a reader (and a future rename) deserves the explicit form, since the
    /// trait's *default* answer is `Terminal` and a missing forward is a
    /// silent "the terminal has the mouse" on a machine where it does not.
    fn pointer_mode(&self) -> crate::ansi::Pointer {
        Terminal::pointer_mode(self)
    }
    fn heal_mouse(&self) {
        use std::sync::atomic::Ordering;
        // Nothing to say while the pointer is the terminal's: the state we
        // would be repeating is the one already in force. Nor while the
        // transcript is up, where taking the pointer would take the selection.
        if !self.grab.load(Ordering::SeqCst) || self.showing_transcript() {
            return;
        }
        let Some(mut out) = screen_output() else {
            return;
        };
        let _ = configure_pointer(&mut out, self.pointer_mode());
        if link_pointer::POINTER.enabled() {
            let hover = self.link_hover.lock().expect("link hover poisoned");
            let _ = link_pointer::POINTER.update_after_terminal_write(&mut out, hover.over_link());
        }
    }
    fn forget(&self) {
        self.painted.forget();
        self.link_hover.lock().expect("link hover poisoned").clear();
        if let Some(mut out) = screen_output() {
            let _ = link_pointer::POINTER.restore(&mut out);
        }
    }
    /// Off the alternate screen, with the pointer and line wrap the
    /// terminal's again, and the text printed where the shell left off — so it
    /// lands in the terminal's own scrollback.
    fn show_transcript(&self, text: &str) -> bool {
        use std::sync::atomic::Ordering;
        let Some(mut out) = screen_output() else {
            return false;
        };
        ensure_console_utf8();
        if self.away.swap(true, Ordering::SeqCst) {
            return true;
        }
        AWAY_FROM_SCREEN.store(true, Ordering::SeqCst);
        self.link_hover.lock().expect("link hover poisoned").clear();
        let _ = link_pointer::POINTER.restore(&mut out);
        let _ = configure_pointer(&mut out, ansi::Pointer::Terminal);
        let _ = out.write_all(crate::terminal_image::delete(self.caps().graphics).as_bytes());
        let _ = out.write_all(ansi::transcript_out().as_bytes());
        let _ = out.flush();
        console_wrap(true);
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
        true
    }
    fn showing_transcript(&self) -> bool {
        self.away.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn back_from_transcript(&self) {
        use std::sync::atomic::Ordering;
        let Some(mut out) = screen_output() else {
            return;
        };
        ensure_console_utf8();
        if !self.away.swap(false, Ordering::SeqCst) {
            return;
        }
        let _ = out.write_all(ansi::transcript_back().as_bytes());
        let _ = out.flush();
        console_wrap(false);
        AWAY_FROM_SCREEN.store(false, Ordering::SeqCst);
        // Pushed again on this screen: they were popped on the way out, so the
        // stack is the same depth it was whatever the terminal keeps per screen.
        if crate::caps::wants_keyboard_protocol() {
            let _ = out.write_all(ansi::KEYS_ON.as_bytes());
        }
        // The whole mode, not the step from a remembered one: going out turned
        // the buttons and their SGR coordinates off, and the hover escape on
        // its own (`?1003h`) would bring motion back without them.
        let pointer = self.pointer_mode();
        let _ = configure_pointer(&mut out, pointer);
        self.painted.forget();
    }
    /// The screen given back the way `restore` gives it — pointer, keys,
    /// paste and focus reporting off, the alternate screen left, the line
    /// discipline the shell's again — then the whole process group stopped, so
    /// a wrapper that started this (a shell script, `npx`) stops with it and
    /// the shell gets its prompt back. On `fg` everything is taken again, keys
    /// typed while stopped are dropped (they were meant for the shell), and the
    /// next frame is painted in full at whatever size the window is now.
    #[cfg(unix)]
    fn suspend(&self) -> bool {
        use std::sync::atomic::Ordering;
        // Decided before the screen is touched: when it cannot stop, nothing
        // on screen may move.
        let Some(signal) = stop_signal() else {
            return false;
        };
        // Keep the handoff serialized through SIGCONT. A concurrent panic
        // must not restore just before we re-enable the terminal modes.
        let Some(mut out) = screen_output() else {
            return false;
        };
        if let Some(herdr) = &self.herdr {
            herdr.release();
        }
        self.link_hover.lock().expect("link hover poisoned").clear();
        let _ = link_pointer::POINTER.restore(&mut out);
        let _ = out.write_all(ansi::MOUSE_OFF.as_bytes());
        let _ = out.write_all(ansi::RESTORE_TITLE.as_bytes());
        let _ = out.write_all(crate::program_status::CLEAR.as_bytes());
        let _ = out.write_all(crate::terminal_image::delete(self.caps().graphics).as_bytes());
        let _ = out.write_all(ansi::leave().as_bytes());
        let _ = out.flush();
        let _ = crossterm::terminal::disable_raw_mode();
        // The screen is the shell's while stopped: a kill or a hang-up that
        // arrives then must not write the way out over the shell's own screen
        // (and, from a background group, stop again on SIGTTOU instead of
        // exiting). Handed back now, and taken again below.
        SCREEN_HELD.store(false, Ordering::SeqCst);
        // SAFETY: signals this process's own group.
        unsafe {
            libc::kill(0, signal);
        }
        // Back: `fg` sent SIGCONT. The shell may have put its own terminal
        // settings back meanwhile, so raw mode is asked for afresh.
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::terminal::enable_raw_mode();
        SCREEN_HELD.store(true, Ordering::SeqCst);
        drop_typed_while_stopped();
        let _ = out.write_all(ansi::enter().as_bytes());
        // Whatever the shell called the window meanwhile is put away again;
        // the next frame names it (the screen forgets what it last said).
        let _ = out.write_all(ansi::SAVE_TITLE.as_bytes());
        if crate::caps::wants_keyboard_protocol() {
            let _ = out.write_all(ansi::KEYS_ON.as_bytes());
        }
        let pointer = self.pointer_mode();
        let _ = configure_pointer(&mut out, pointer);
        self.painted.forget();
        true
    }
    fn set_title(&self, title: &str) {
        let Some(mut out) = screen_output() else {
            return;
        };
        let _ = out.write_all(crate::ansi::set_title(title).as_bytes());
        let _ = out.flush();
    }
    fn report_status(&self, status: crate::program_status::ProgramStatus) {
        // Herdr is told by name instead. Told both ways, it keeps the name of
        // whichever came first, and from the sequence that is only "agent".
        if self.herdr.is_some() {
            return;
        }
        let Some(mut out) = screen_output() else {
            return;
        };
        let _ = out.write_all(status.sequence().as_bytes());
        let _ = out.flush();
    }
    fn report_agent(&self, report: crate::herdr::Report) {
        if let Some(herdr) = &self.herdr {
            herdr.report(report);
        }
    }
    fn copy(&self, text: &str) -> Copied {
        if text.is_empty() {
            return Copied::HandedOver;
        }
        // Both paths, because either can be unavailable and they fail
        // differently. OSC 52 crosses ssh (and tmux, handed to tmux itself),
        // but the terminal may refuse it — iTerm2 ships with clipboard access *off* and the refusal is
        // silent, which is a copy that looks like it worked. A local helper
        // always works locally and is the wrong machine over ssh. Doing both
        // means the copy lands whichever of those is true; writing the same
        // text to the same clipboard twice costs nothing.
        let terminal_result = send_to_terminal(text);
        // Decided once: in tmux it is a question to the server, and the same
        // copy must not take the local road on one answer and not the next.
        let remote = self.remote_clipboard();
        #[cfg(target_os = "linux")]
        if !remote {
            // GNOME does not expose the data-control protocol used by native
            // Wayland clipboard libraries. wl-copy also supports its regular
            // data-device protocol; prefer it over the XWayland bridge.
            if std::env::var_os("WAYLAND_DISPLAY").is_some()
                && clipboard_helper("wl-copy", &["--type", "text/plain;charset=utf-8"], text)
            {
                return Copied::Here;
            }
            let mut owner = self.clipboard.lock().expect("clipboard poisoned");
            if owner.is_none() {
                *owner = system_clipboard::Clipboard::new().ok();
            }
            if owner
                .as_mut()
                .is_some_and(|board| board.set_text(text.to_owned()).is_ok())
            {
                return Copied::Here;
            }
            return if local_clipboard(text) {
                Copied::Here
            } else {
                terminal_result.err().unwrap_or(Copied::LocalUnavailable)
            };
        }
        if remote {
            return terminal_result.err().unwrap_or(Copied::RemoteHandedOver);
        }
        // 这一句是唯一能确认的那一半 —— OSC 52 写出去了不等于终端收下了。
        match local_clipboard(text) {
            true => Copied::Here,
            false => terminal_result.err().unwrap_or(Copied::HandedOver),
        }
    }
    fn remote_clipboard(&self) -> bool {
        crate::caps::remote_session()
    }
    fn clipboard_unresponsive(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            CLIPBOARD_STALL.holding(std::time::Instant::now())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            false
        }
    }
    fn clipboard_image(&self) -> Option<atomcode_kernel::message::ImageContent> {
        if self.remote_clipboard() {
            #[cfg(target_os = "linux")]
            return crate::x11_forward::read(read_clipboard_image);
            #[cfg(not(target_os = "linux"))]
            return None;
        }
        clipboard_diagnostic("paste_image", read_clipboard_image)
    }
    #[cfg(target_os = "macos")]
    fn clipboard_mark_unavailable(&self) -> bool {
        self.clipboard_unresponsive() || self.image_marks.unavailable()
    }
    /// The look has a road of its own, and its own gate: a look that could not
    /// read says so here, and the hint does not record an empty clipboard where
    /// there was only no answer. The same two gates macOS reads
    /// (`clipboard_unresponsive` and `image_marks.unavailable`).
    #[cfg(target_os = "linux")]
    fn clipboard_mark_unavailable(&self) -> bool {
        self.clipboard_unresponsive() || clipboard_unix::look_unavailable()
    }
    #[cfg(target_os = "linux")]
    fn clipboard_taken_mark(&self) -> Option<u64> {
        clipboard_unix::taken_mark()
    }
    fn clipboard_image_mark(&self) -> Option<u64> {
        // Not through a forwarded display either: this is the look nobody asked
        // for, and it would carry every screenshot across the network.
        if self.remote_clipboard() {
            return None;
        }
        clipboard_diagnostic("image_mark", || {
            #[cfg(windows)]
            {
                windows_clipboard_image_mark()
            }
            #[cfg(target_os = "macos")]
            {
                self.image_marks.read()
            }
            #[cfg(target_os = "linux")]
            {
                clipboard_unix::look_mark()
            }
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            {
                let (width, height, rgba) = clipboard_rgba()?;
                Some(pixel_fingerprint(width, height, &rgba))
            }
        })
    }
    fn clipboard_text(&self) -> Option<String> {
        if self.remote_clipboard() {
            #[cfg(target_os = "linux")]
            return crate::x11_forward::read(read_clipboard_text);
            #[cfg(not(target_os = "linux"))]
            return None;
        }
        clipboard_diagnostic("paste_text", read_clipboard_text)
    }
    fn restore(&self) {
        if let Some(mut out) = screen_output().filter(|_| !self.showing_transcript()) {
            let _ = out.write_all(crate::terminal_image::delete(self.caps().graphics).as_bytes());
        }
        self.painted.forget();
        // The same path a panic takes, so an ordinary exit and a crash cannot
        // give the screen back two different ways — and so the second caller
        // is a no-op rather than a double `dup2`.
        emergency_restore();
        // The screen is already back, so the wait is not seen on it. A killed
        // process skips this; Herdr finds the shell's prompt by itself.
        if let Some(herdr) = &self.herdr {
            herdr.release();
        }
        // Last, so anything it has to report is printed to a terminal that is
        // back in its normal mode.
        if let Some(held) = &self.stderr {
            give_back_stderr(held);
        }
    }
}

impl Drop for Terminal {
    /// Restores on every path out, including a panic. Without this a crash
    /// leaves the user in a raw-mode alternate screen with no echo.
    fn drop(&mut self) {
        if self.raw {
            self.restore();
        }
    }
}

/// 一次复制,以及能不能确认它成了。
///
/// **两件事,不是一件。** 一个本机助手(`pbcopy`、`wl-copy`…)收下了它,就是
/// 在剪贴板里了,这能确认。而 OSC 52 是把字节写给终端**然后没有下文**——
/// 终端不回话,它也可能悄悄拒掉:iTerm2 出厂就把剪贴板访问关着,而 ssh 上
/// OSC 52 是唯一的路。
///
/// 两种都写成「已复制」的那一次,人会去别处粘贴,粘出上一次复制的东西,
/// 然后找半天。所以不能确认的时候就说不能确认。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    /// 本机助手收下了 —— 它在这台机器的剪贴板里。
    Here,
    /// 只交给了终端。成没成只有终端知道,而它不说。
    HandedOver,
    /// OSC 52 was sent over SSH, without acknowledging clipboard access.
    RemoteHandedOver,
    /// Terminal output failed before copying could be requested.
    SendFailed,
    /// The full terminal payload exceeds the limit; never truncate a selection.
    TooLarge,
    /// Local clipboard access failed; the terminal request remains unconfirmed.
    LocalUnavailable,
}

impl Copied {
    /// 把一句「复制好了」补成实话。
    pub fn words(self, said: impl Into<String>) -> String {
        let said = said.into();
        match self {
            Copied::Here => said,
            Copied::SendFailed => crate::i18n::t(crate::i18n::Msg::CopySendFailed).into_owned(),
            Copied::TooLarge => crate::i18n::t(crate::i18n::Msg::CopyTooLarge).into_owned(),
            Copied::HandedOver => crate::i18n::t(crate::i18n::Msg::CopyHandedOver).into_owned(),
            Copied::RemoteHandedOver => {
                crate::i18n::t(crate::i18n::Msg::CopyRemoteHandedOver).into_owned()
            }
            Copied::LocalUnavailable => {
                crate::i18n::t(crate::i18n::Msg::CopyLocalUnavailable).into_owned()
            }
        }
    }
}

/// Bound only the terminal payload; native clipboard writes keep the full text.
const OSC52_MAX_RAW_BYTES: usize = 100_000;

/// The terminal half of a copy. Inside tmux an application's OSC 52 is dropped
/// under the default `set-clipboard external`, so the text is handed to tmux
/// (`load-buffer -w`, tmux 3.2+) to forward as its own copy, to every client
/// that can take one; when tmux cannot, the escape goes out directly, which
/// `set-clipboard on` still accepts.
fn send_to_terminal(text: &str) -> Result<(), Copied> {
    if text.len() > OSC52_MAX_RAW_BYTES {
        return Err(Copied::TooLarge);
    }
    let mut forwarded = false;
    for client in crate::tmux::clipboard_clients() {
        forwarded |= clipboard_helper("tmux", &["load-buffer", "-w", "-t", &client, "-"], text);
    }
    if forwarded {
        return Ok(());
    }
    send_clipboard(screen_output().ok_or(Copied::SendFailed)?, text)
}

fn send_clipboard(mut out: impl std::io::Write, text: &str) -> Result<(), Copied> {
    if text.len() > OSC52_MAX_RAW_BYTES {
        return Err(Copied::TooLarge);
    }
    out.write_all(ansi::set_clipboard(text).as_bytes())
        .and_then(|()| out.flush())
        .map_err(|_| Copied::SendFailed)
}

/// Translate a crossterm event. `None` for events this UI has no use for.
/// How long to wait for a second keystroke before deciding a lone one was lone.
///
/// A person typing at 200 words a minute puts ~60ms between characters; a
/// terminal replaying a paste as keystrokes puts well under one. 4ms is far
/// enough below the first and above the second that the two never meet — which
/// matters more than it sounds, because getting it wrong in the generous
/// direction means a fast typist's `hi<Enter>` is read as a paste and never
/// sent.
pub const BURST_PENDING: std::time::Duration = std::time::Duration::from_millis(4);

/// And how long to wait once a second one has arrived — i.e. once this really
/// is a burst.
///
/// Once two keys arrive within BURST_PENDING, bridge short terminal record
/// gaps. Keep this below the 60ms cadence used by the human-typing regression;
/// lone keys still pay only BURST_PENDING. Without this, a newline in the next
/// terminal record becomes a submit rather than part of the paste.
pub const BURST_ACTIVE: std::time::Duration = std::time::Duration::from_millis(40);

/// The most characters gathered into one synthesised paste.
pub const BURST_CAP: usize = 8192;

/// Whether the terminal's input can carry a paste as one (bracketed paste). On
/// Windows it is read as console key records, which have no such event: every
/// paste there arrives as keystrokes, whatever the terminal.
pub const PASTES_MARKED: bool = !cfg!(windows);

/// Maximum non-newline characters in a single-line run ending with one `\n`
/// that is treated as fast typing followed by Enter rather than a pasted line
/// whose next chunk was delayed past [`BURST_ACTIVE`].
pub const SINGLE_LINE_ENTER_MAX_CHARS: usize = 256;

/// `Some(true)` for a bare ↑ press/repeat, `Some(false)` for a bare ↓, `None` for
/// anything else — the keys a terminal turns the wheel into (`pump_input`).
pub fn bare_arrow(event: &crossterm::event::Event) -> Option<bool> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    let Event::Key(k) = event else { return None };
    if !matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat)
        || k.modifiers != KeyModifiers::NONE
    {
        return None;
    }
    match k.code {
        KeyCode::Up => Some(true),
        KeyCode::Down => Some(false),
        _ => None,
    }
}

/// The character a key event would contribute to a paste, if it could be part
/// of one.
///
/// Enter is `\n` and Tab is `\t` — a terminal with no bracketed paste sends a
/// pasted newline as the Enter key, which is the whole reason this exists. A
/// chord is never part of a paste: `Ctrl+K` in the middle of a burst is a
/// person interrupting it, not text.
pub fn burst_char(event: &crossterm::event::Event) -> Option<char> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    let Event::Key(k) = event else { return None };
    if k.kind != KeyEventKind::Press {
        return None;
    }
    if k.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match k.code {
        KeyCode::Char(c) => Some(c),
        KeyCode::Enter => Some('\n'),
        KeyCode::Tab => Some('\t'),
        _ => None,
    }
}

/// Whether a run of keystrokes that arrived too fast to be typed is a paste.
///
/// **It has to be a multi-line run.** That is not a heuristic about what pastes
/// look like, it is the whole of the damage being prevented: a single-line
/// paste replayed as keystrokes simply types itself and no harm is done — with
/// one exception: a tab inside the text never types itself (Tab never inserts
/// one in this composer; the key accepts a completion, moves focus to the
/// team, cycles the mode), so it can only have come from a paste and lands as
/// text. A tab at the end of the typed line is different — it is this
/// composer's own key, and a buffered keystroke batch must land it as that
/// operation, not swallow it into text. While a multi-line run **submits every
/// line as its own message** — the person pastes twenty lines and sends twenty
/// messages, and there is no undoing that from the composer. Likewise, a short
/// single line ending with one trailing
/// newline (`"abc\n"`, `"/quit\n"`) is fast typing followed by Enter and must
/// remain keystrokes so Enter submits instead of inserting a literal newline.
/// Two shapes arrive the same way and are not typing: an input method
/// committing a candidate — a lone character plus Enter (`"好\n"`, `"a\n"`),
/// or any full-width character in the line (`"你好\n"`), which nobody types
/// fast — where replaying Enter would submit the candidate as a message.
/// Those stay pastes, which `insert_paste` turns into clean composer text.
/// Longer single-line chunks also stay protected as pastes in case a slow
/// multi-line paste paused past [`BURST_ACTIVE`] after a long first line.
///
/// The other false positive worth excluding is an IME's run of candidates:
/// JetBrains' terminal commits each candidate as a character followed by
/// Enter, so three or more such pairs arrive as lines averaging a character
/// each — that and nothing else; a real paste of three lines has words in them.
///
/// `pastes_marked`: the terminal says itself what is pasted ([`PASTES_MARKED`]),
/// so a short line and its Enter can only be typing. Where nothing says so, the
/// two arrive alike, and a line copied whole must not be sent for being pasted:
/// it lands in the composer, one more Enter from being sent.
pub fn is_paste_burst(chars: &[char], pastes_marked: bool) -> bool {
    if chars.len() < 2 {
        return false;
    }
    // A tab inside the text (followed by anything but the trailing newline) is
    // pasted text: replaying it would operate on the UI instead of landing the
    // character. A tab at the end of the line stays the composer's own key and
    // falls through to the newline rules below.
    let interior_tab = chars
        .iter()
        .enumerate()
        .any(|(i, c)| *c == '\t' && chars[i + 1..].iter().any(|next| *next != '\n'));
    if interior_tab {
        return true;
    }
    let newlines = chars.iter().filter(|c| **c == '\n').count();
    if newlines == 0 || !chars.iter().any(|c| !c.is_whitespace()) {
        return false;
    }
    let lines = newlines + 1;
    let printed = chars.len() - newlines;
    // A lone character plus Enter is one IME candidate commit (`"好\n"`), and
    // a full-width character says the same of a longer one (`"你好\n"`):
    // nobody types full-width text fast. Keep them pastes so `insert_paste`
    // lands the candidate instead of replaying Enter into a submit. Anything
    // else longer before the newline is fast typing (a tab inside the text is
    // already a paste above; a trailing tab stays the composer's own key).
    // The width scan sits last,
    // behind the cheap guards: only a strip-exemption candidate pays for it.
    if pastes_marked
        && newlines == 1
        && chars.last() == Some(&'\n')
        && printed > 1
        && printed <= SINGLE_LINE_ENTER_MAX_CHARS
        && !chars[..chars.len() - 1].iter().any(|c| ime_composed(*c))
    {
        return false;
    }
    // Mean of one character per line or less: an IME's candidates, not prose.
    !(lines >= 3 && printed <= lines)
}

/// Whether an input method composed this character: no keystroke produces a
/// full-width one, so a fast run with one in it is a commit, not typing.
/// Unicode width is the authority here, not a table of our own
/// (`crate::width::the_authority_is_unicode_width_not_our_own_table`).
fn ime_composed(c: char) -> bool {
    unicode_width::UnicodeWidthChar::width(c) == Some(2)
}

/// Only repeat editing/navigation keys. Repeating Enter or a command chord
/// must not submit again, quit, or toggle a panel. Keep modifiers intact so
/// the normal keymap still decides what an accepted key means.
fn repeats_editing(code: crossterm::event::KeyCode, mods: crossterm::event::KeyModifiers) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    match code {
        // With Ctrl or Alt these go by word, which is held down just the same.
        KeyCode::Backspace | KeyCode::Left | KeyCode::Right => {
            (mods & !KeyModifiers::SHIFT).is_empty()
                || mods == KeyModifiers::CONTROL
                || mods == KeyModifiers::ALT
        }
        KeyCode::Char('b' | 'f') => mods == KeyModifiers::ALT,
        KeyCode::Delete | KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
            (mods & !KeyModifiers::SHIFT).is_empty()
        }
        KeyCode::Char('h' | '?') => mods == KeyModifiers::CONTROL,
        _ => false,
    }
}

pub fn from_crossterm(event: crossterm::event::Event) -> Option<Input> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::event::{MouseButton, MouseEventKind};
    match event {
        Event::Resize(w, h) => Some(Input::Resize(w, h)),
        Event::Paste(text) => Some(Input::Paste(text)),
        // 窗口进出焦点。屏幕自己不画它,但「刚才有没有人在看」是一条回合
        // 结束时要用的事实:人看着它做完的那一次不该弹通知,而真正需要
        // 通知的那一次正是人不在的时候。存成一个全局,因为发通知的是宿主
        // 那一侧(屏幕碰不到操作系统),两边隔着一条事件通道。
        Event::FocusGained => {
            atomcode_capabilities::notify::set_terminal_focus_state(Some(true));
            Some(Input::Focus(true))
        }
        Event::FocusLost => {
            atomcode_capabilities::notify::set_terminal_focus_state(Some(false));
            Some(Input::Focus(false))
        }
        // Press, not release: a fold should happen under the finger. A move is
        // reported rather than dropped — the menu is the one thing here that
        // follows a pointer and it needs to know which row it is over. The
        // terminal sends these whether or not anyone reads them (crossterm
        // captures with any-motion tracking on), so the reader is the whole
        // cost.
        Event::Mouse(m) => {
            let click = match m.kind {
                MouseEventKind::Down(MouseButton::Left)
                    if m.modifiers.contains(crossterm::event::KeyModifiers::SHIFT) =>
                {
                    Click::ShiftPress
                }
                MouseEventKind::Down(MouseButton::Left) => Click::Press,
                // The secondary button opens a menu; it is never a caret and
                // never a selection, which is why it is a distinct `Click`
                // rather than a second `Press`.
                MouseEventKind::Down(MouseButton::Right) => Click::RightPress,
                MouseEventKind::Down(MouseButton::Middle) => Click::MiddlePress,
                MouseEventKind::Drag(MouseButton::Left) => Click::Drag,
                MouseEventKind::Up(MouseButton::Left) => Click::Release,
                MouseEventKind::Moved => Click::Hover,
                MouseEventKind::ScrollUp => Click::WheelUp,
                MouseEventKind::ScrollDown => Click::WheelDown,
                _ => return None,
            };
            Some(Input::Mouse(click, m.column, m.row))
        }
        Event::Key(k)
            if k.kind == KeyEventKind::Press
                || (k.kind == KeyEventKind::Repeat && repeats_editing(k.code, k.modifiers)) =>
        {
            let key = match k.code {
                KeyCode::Char(c) => Key::Char(c),
                KeyCode::Enter => Key::Enter,
                KeyCode::Backspace => Key::Backspace,
                KeyCode::Delete => Key::Delete,
                KeyCode::Tab => Key::Tab,
                KeyCode::BackTab => Key::BackTab,
                KeyCode::Esc => Key::Esc,
                KeyCode::Up => Key::Up,
                KeyCode::Down => Key::Down,
                KeyCode::Left => Key::Left,
                KeyCode::Right => Key::Right,
                KeyCode::Home => Key::Home,
                KeyCode::End => Key::End,
                KeyCode::PageUp => Key::PageUp,
                KeyCode::PageDown => Key::PageDown,
                KeyCode::F(n) => Key::F(n),
                _ => return None,
            };
            Some(Input::Key(KeyPress::new(
                key,
                Mods {
                    ctrl: k.modifiers.contains(KeyModifiers::CONTROL),
                    alt: k.modifiers.contains(KeyModifiers::ALT),
                    shift: k.modifiers.contains(KeyModifiers::SHIFT),
                    // Cmd on macOS arrives as SUPER (and as META on some
                    // terminals); either way it must not be dropped, or `Cmd+C`
                    // collapses to a bare `c` and lands in the field.
                    cmd: k.modifiers.contains(KeyModifiers::SUPER)
                        || k.modifiers.contains(KeyModifiers::META),
                },
            )))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[derive(Default)]
    struct FrameWriter {
        bytes: Vec<u8>,
        flushes: usize,
        fail_write: bool,
        fail_flush: bool,
    }

    impl std::io::Write for FrameWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.fail_write {
                return Err(std::io::Error::other("write failed"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes += 1;
            if self.fail_flush {
                Err(std::io::Error::other("flush failed"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn console_utf8_setup_requires_both_code_pages_to_succeed() {
        assert!(require_utf8_code_pages(65001, 65001).is_ok());
        for (input, output) in [(936, 65001), (65001, 936), (936, 936), (0, 0)] {
            let error = require_utf8_code_pages(input, output)
                .unwrap_err()
                .to_string();
            assert!(error.contains("UTF-8") && error.contains("Windows Terminal"));
            assert!(error.contains(&format!("输入 {input}，输出 {output}")));
        }
    }

    #[test]
    fn first_frame_is_timed_only_once_after_a_nonempty_flush() {
        let process = std::time::Instant::now();
        let ui = std::time::Instant::now();
        let clock = Mutex::new(Some((process, ui)));
        let mut out = FrameWriter::default();
        assert!(write_frame_patch(&mut out, "", &clock).unwrap().is_none());
        assert_eq!(out.flushes, 0);
        let (total, ui) = write_frame_patch(&mut out, "first frame", &clock)
            .unwrap()
            .unwrap();
        assert!(total >= ui);
        assert_eq!(out.bytes, b"first frame");
        assert_eq!(out.flushes, 1);
        assert!(write_frame_patch(&mut out, "second frame", &clock)
            .unwrap()
            .is_none());
        assert_eq!(out.flushes, 2);
        let unarmed = Mutex::new(None);
        assert!(write_frame_patch(&mut out, "no timing requested", &unarmed)
            .unwrap()
            .is_none());
    }

    #[test]
    fn failed_frame_write_or_flush_does_not_consume_the_startup_sample() {
        for fail_write in [true, false] {
            let now = std::time::Instant::now();
            let clock = Mutex::new(Some((now, now)));
            let mut out = FrameWriter {
                fail_write,
                fail_flush: !fail_write,
                ..Default::default()
            };
            assert!(write_frame_patch(&mut out, "first frame", &clock).is_err());
            assert_eq!(out.flushes, usize::from(!fail_write));
            out.fail_write = false;
            out.fail_flush = false;
            assert!(write_frame_patch(&mut out, "retry", &clock)
                .unwrap()
                .is_some());
            assert!(write_frame_patch(&mut out, "next frame", &clock)
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn editing_key_repeats_preserve_modifiers_and_releases_stay_ignored() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        for code in [
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
        ] {
            for mods in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
                let press = KeyEvent::new(code, mods);
                let mut repeat = press;
                repeat.kind = KeyEventKind::Repeat;
                assert!(from_crossterm(Event::Key(repeat)).is_some(), "{repeat:?}");
                assert_eq!(
                    from_crossterm(Event::Key(repeat)),
                    from_crossterm(Event::Key(press))
                );
                let mut release = press;
                release.kind = KeyEventKind::Release;
                assert_eq!(from_crossterm(Event::Key(release)), None);
            }
        }
        for (code, mods) in [
            (KeyCode::Char('h'), KeyModifiers::CONTROL),
            (KeyCode::Char('?'), KeyModifiers::CONTROL),
            (KeyCode::Left, KeyModifiers::CONTROL),
            (KeyCode::Right, KeyModifiers::ALT),
            (KeyCode::Backspace, KeyModifiers::CONTROL),
            (KeyCode::Char('b'), KeyModifiers::ALT),
        ] {
            let mut key = KeyEvent::new(code, mods);
            let press = from_crossterm(Event::Key(key));
            key.kind = KeyEventKind::Repeat;
            assert_eq!(from_crossterm(Event::Key(key)), press);
        }
    }

    #[test]
    fn command_key_repeats_cannot_submit_quit_or_toggle_panels() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        for (code, mods) in [
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::Enter, KeyModifiers::SHIFT),
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Tab, KeyModifiers::NONE),
            (KeyCode::F(2), KeyModifiers::NONE),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
            (KeyCode::Char('d'), KeyModifiers::CONTROL),
            (KeyCode::Char('o'), KeyModifiers::CONTROL),
            (KeyCode::Char('x'), KeyModifiers::CONTROL),
            (KeyCode::Char('x'), KeyModifiers::NONE),
            (
                KeyCode::Char('h'),
                KeyModifiers::ALT | KeyModifiers::CONTROL,
            ),
            (KeyCode::Backspace, KeyModifiers::SUPER),
        ] {
            let mut key = KeyEvent::new(code, mods);
            assert!(
                from_crossterm(Event::Key(key)).is_some(),
                "press still works: {key:?}"
            );
            key.kind = KeyEventKind::Repeat;
            assert_eq!(from_crossterm(Event::Key(key)), None, "{key:?}");
        }
    }

    #[test]
    fn a_windows_pipe_transport_is_rejected_before_screen_takeover() {
        let error = require_console_io(false).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert!(error.to_string().contains("winpty"));
        assert!(require_console_io(true).is_ok());
    }
    /// A console's table is in its own order and ANSI swaps red and blue; the
    /// background and text colour are the attribute's two halves. PowerShell's
    /// window is the case: navy ground (index 5, remapped), near-white text
    /// (index 6, remapped).
    #[test]
    fn a_console_colour_table_becomes_the_palette() {
        let mut table = [0u32; 16];
        let colorref = |(r, g, b): (u32, u32, u32)| (b << 16) | (g << 8) | r;
        table[1] = colorref((0, 55, 218)); // console blue
        table[4] = colorref((197, 15, 31)); // console red
        table[5] = colorref((1, 36, 86)); // PowerShell's background
        table[6] = colorref((238, 237, 240)); // PowerShell's text
        let (bg, fg, slots) = super::console_palette(0x56, &table);
        assert_eq!(bg, (1, 36, 86));
        assert_eq!(fg, (238, 237, 240));
        let slot = |n: u8| slots.iter().find(|(i, _)| *i == n).map(|(_, rgb)| *rgb);
        assert_eq!(slot(1), Some((197, 15, 31)), "ANSI 1 is red");
        assert_eq!(slot(4), Some((0, 55, 218)), "ANSI 4 is blue");
        assert_eq!(slot(5), Some((1, 36, 86)), "magenta stays");
        assert_eq!(slots.len(), 16);
    }
    use super::*;

    #[test]
    fn real_terminal_settings_cannot_bypass_a_disabled_mouse_gate() {
        // A child provides a cold capability cache without changing parallel tests' env.
        const CHILD: &str = "ATOMCODE_TEST_MOUSE_GATE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "surface::tests::real_terminal_settings_cannot_bypass_a_disabled_mouse_gate",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("ATOMCODE_MOUSE", "0")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let terminal = test_terminal(true);
        terminal.set_mouse(true);
        assert!(
            !terminal.mouse(),
            "settings bypassed the effective mouse gate"
        );
        assert_eq!(terminal.pointer_mode(), ansi::Pointer::Terminal);
    }

    fn test_terminal(away: bool) -> Terminal {
        Terminal {
            raw: false,
            herdr: None,
            state: std::sync::atomic::AtomicU8::new(pointer_state(ansi::Pointer::Terminal)),
            grab: std::sync::atomic::AtomicBool::new(false),
            wanted: std::sync::atomic::AtomicBool::new(false),
            hover: std::sync::atomic::AtomicBool::new(false),
            caps: Mutex::new(crate::caps::Caps::default()),
            #[cfg(unix)]
            pending_probe: Mutex::new(None),
            painted: LastPainted::default(),
            startup: Mutex::new(None),
            link_hover: Mutex::new(link_pointer::LinkHover::default()),
            #[cfg(target_os = "linux")]
            clipboard: Mutex::new(None),
            #[cfg(target_os = "macos")]
            image_marks: Default::default(),
            away: std::sync::atomic::AtomicBool::new(away),
            stderr: None,
            margin: 0,
        }
    }

    #[test]
    fn a_worker_panic_ends_all_screen_output() {
        // Isolate the global hook and capture the real terminal's writes.
        const CHILD: &str = "ATOMCODE_TEST_SCREEN_PANIC_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "surface::tests::a_worker_panic_ends_all_screen_output",
                    "--nocapture",
                    "--color",
                    "never",
                ])
                .env(CHILD, "1")
                .env("ATOMCODE_MOUSE", "1")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let bytes = String::from_utf8_lossy(&output.stdout);
            let (before, after) = bytes
                .split_once(ansi::ALT_SCREEN_OFF)
                .expect("restored screen");
            assert!(
                before.contains(ansi::MOUSE_ON) && before.contains(ansi::MOUSE_OFF),
                "{before:?}"
            );
            assert!(!after.contains('\x1b'), "late terminal output: {after:?}");
            return;
        }

        drop(arm_panic_restore());
        let terminal = test_terminal(false);
        terminal.set_mouse(true);
        // A hook also runs when the panicking thread already owns stdout.
        let worker = std::thread::spawn(|| {
            let _out = screen_output().expect("screen held by worker");
            panic!("simulated worker panic");
        });
        assert!(worker.join().is_err());
        // The UI may still have a tick and a frame to process before abort.
        terminal.heal_mouse();
        terminal.present(&Frame::new(12, 2));
        terminal.set_motion(true);
        terminal.set_title("late title");
        terminal.show_transcript("late transcript");
        terminal.back_from_transcript();
        terminal.restore();
    }

    /// A console's own mode is the answer where there is a console: crossterm
    /// says yes whenever `TERM` is set even if turning the mode on failed, and
    /// on a console too old for the mode that yes was a screen of escape text.
    /// Where the output is not a console (mintty, a pipe), crossterm's reading
    /// of `TERM` is all there is.
    #[test]
    fn a_console_that_did_not_take_the_mode_does_not_speak_ansi() {
        assert!(!speaks_ansi_given(true, Some(false)), "TERM set, mode off");
        assert!(speaks_ansi_given(false, Some(true)), "the mode is on");
        assert!(
            speaks_ansi_given(true, None),
            "not a console: crossterm's say"
        );
        assert!(!speaks_ansi_given(false, None));
    }
    use crate::frame::{Line, Rect};

    #[cfg(unix)]
    #[test]
    fn clipboard_helpers_must_accept_the_text_and_exit_successfully() {
        assert!(clipboard_helper(
            "sh",
            &["-c", "test \"$(cat)\" = '中文 clipboard'"],
            "中文 clipboard"
        ));
        assert!(!clipboard_helper(
            "sh",
            &["-c", "cat >/dev/null; exit 1"],
            "text"
        ));
        assert!(!clipboard_helper(
            "/nonexistent/atomcode-clipboard",
            &[],
            "text"
        ));
    }

    #[test]
    fn unavailable_local_copy_explains_how_to_retry() {
        let message = Copied::LocalUnavailable.words("已复制");
        assert!(!message.starts_with("已复制"));
        assert!(message.contains("wl-clipboard"));
        assert!(message.contains("Ctrl+G"));
    }

    #[cfg(unix)]
    #[test]
    fn a_clipboard_helper_that_never_reads_or_exits_is_bounded() {
        let started = std::time::Instant::now();
        assert!(!clipboard_helper_with_timeout(
            "sh",
            &["-c", "exec sleep 30"],
            &"x".repeat(1024 * 1024),
            std::time::Duration::from_millis(50),
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    /// 一次不能确认的复制,不许说成一次复制好了的。
    ///
    /// OSC 52 是写出去就没有下文的:终端不回话,而它可能悄悄拒掉(iTerm2
    /// 出厂就关着剪贴板访问),ssh 上这还是唯一的路。两种都写成同一句的那
    /// 一次,人去别处粘贴,粘出的是上一次复制的东西,然后找半天。
    ///
    /// 反面才是理由,所以这条钉的是**两句话不一样**:把不能确认的那半也
    /// 原样返回,这条就红 —— 而屏幕上一切照旧。
    #[test]
    fn terminal_copy_limits_utf8_bytes_without_truncating() {
        let mut out = Vec::new();
        let at_limit = "x".repeat(OSC52_MAX_RAW_BYTES);
        assert_eq!(send_clipboard(&mut out, &at_limit), Ok(()));
        assert_eq!(out, ansi::set_clipboard(&at_limit).as_bytes());
        out.clear();
        assert_eq!(
            send_clipboard(&mut out, &"中".repeat(33_334)),
            Err(Copied::TooLarge)
        );
        assert!(
            out.is_empty(),
            "oversized copies must not emit partial escape sequences"
        );
    }

    #[test]
    fn terminal_copy_reports_both_write_and_flush_failures() {
        struct Fails {
            flush: bool,
        }
        impl std::io::Write for Fails {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.flush {
                    Ok(bytes.len())
                } else {
                    Err(std::io::ErrorKind::BrokenPipe.into())
                }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }
        for flush in [false, true] {
            assert_eq!(
                send_clipboard(Fails { flush }, "hello"),
                Err(Copied::SendFailed)
            );
        }
    }

    #[test]
    fn remote_copy_explains_the_native_selection_fallback() {
        let message = Copied::RemoteHandedOver.words("已复制");
        assert!(!message.starts_with("已复制"));
        // Browser terminals share this path without an SSH connection.
        assert!(!message.contains("SSH"));
        assert!(message.contains("Ctrl+G"));
        assert!(message.contains("Cmd+C"));
    }

    #[test]
    fn a_copy_that_cannot_be_confirmed_does_not_say_it_was_copied() {
        let done = Copied::Here.words("已复制");
        let maybe = Copied::HandedOver.words("已复制");
        assert_eq!(done, "已复制", "确认了的那一句原样");
        assert_ne!(maybe, done, "没确认的不能是同一句话:{maybe}");
        assert!(!maybe.starts_with("已复制"), "不能用成功提示开头:{maybe}");

        // 而一块答不上来的屏幕默认是「不能确认」,不是「成了」—— 这是安全的
        // 那一侧,也是每个自己不实现 `copy` 的 surface 得到的答案。
        struct Mute;
        impl Surface for Mute {
            fn describe(&self) -> String {
                "mute".into()
            }
            fn size(&self) -> (u16, u16) {
                (80, 24)
            }
            fn present(&self, _frame: &Frame) {}
        }
        assert_eq!(Mute.copy("x"), Copied::HandedOver);
    }

    /// Being killed still gives the screen back.
    ///
    /// The three named here rather than read from [`FATAL_SIGNALS`]: a test
    /// that looped over the same constant would stay green when a signal was
    /// dropped from it, which is the one change this exists to catch. `SIGHUP`
    /// is the one people forget and the one that fires when a terminal window
    /// is closed or an ssh link drops.
    ///
    /// What is judged is that a handler of ours is installed. That the handler
    /// then restores the tty cannot be judged from in here — it ends by
    /// re-raising, so the process that asserted it would be gone.
    #[cfg(unix)]
    #[test]
    fn a_kill_signal_is_caught_so_the_terminal_is_given_back() {
        arm_signal_restore();
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: querying the current disposition; a null `act` changes
            // nothing.
            let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
            unsafe { libc::sigaction(sig, std::ptr::null(), &mut current) };
            assert_eq!(
                current.sa_sigaction, on_fatal_signal as *const () as libc::sighandler_t,
                "signal {sig} is still on its default disposition: \
                 killed this way, the terminal is left raw and on the alternate screen"
            );
        }
    }

    #[test]
    fn a_headless_surface_keeps_every_frame_not_just_the_last() {
        let s = Headless::new(10, 2);
        for n in 0..3 {
            let mut f = Frame::new(10, 2);
            f.place(
                "m",
                Rect::new(0, 0, 10, 1),
                vec![Line::raw(format!("f{n}"))],
            );
            s.present(&f);
        }
        assert_eq!(s.frame_count(), 3, "the sequence is what a test asserts on");
        assert_eq!(s.frames()[0].rows()[0].trim(), "f0");
        assert_eq!(s.text().lines().next().unwrap().trim(), "f2");
    }

    #[test]
    fn the_bytes_are_available_for_an_external_oracle() {
        let s = Headless::new(6, 1);
        let mut f = Frame::new(6, 1);
        f.place("m", Rect::new(0, 0, 6, 1), vec![Line::raw("hi")]);
        s.present(&f);
        assert!(s.bytes().contains("\x1b[1;1Hhi"));
    }

    #[test]
    fn a_key_press_is_constructible_without_a_keyboard() {
        assert_eq!(KeyPress::ctrl('c').mods, Mods::CTRL);
        assert_eq!(KeyPress::ch('a').key, Key::Char('a'));
    }

    /// A screen of `n` rows where only the last one animates.
    fn screen(rows: u16, last: &str) -> Frame {
        let mut f = Frame::new(20, rows);
        for y in 0..rows - 1 {
            f.place(
                format!("m{y}"),
                Rect::new(0, y, 20, 1),
                vec![Line::raw(format!("row {y}"))],
            );
        }
        f.place(
            "status",
            Rect::new(0, rows - 1, 20, 1),
            vec![Line::raw(last)],
        );
        f
    }

    #[test]
    fn an_unchanged_screen_is_not_repainted_at_all() {
        // The defect this closes: the spinner asks to be woken nine times a
        // second, and every wake-up used to reach the terminal as a full erase
        // and a full redraw — on an idle screen, with nothing to redraw.
        let a = ansi::encode_rows(&screen(6, "idle"), crate::caps::Caps::default());
        let b = ansi::encode_rows(&screen(6, "idle"), crate::caps::Caps::default());
        assert!(
            b.patch_from(Some(&a)).is_empty(),
            "an identical frame has nothing to say"
        );
        assert!(
            !b.patch_from(None).is_empty(),
            "but a first paint still draws"
        );
    }

    #[test]
    fn only_the_row_that_moved_is_repainted() {
        // A spinner is one row. Repainting six because one of them ticked is
        // what a terminal sees as the screen never settling.
        let caps = crate::caps::Caps::default();
        let a = ansi::encode_rows(&screen(6, "· thinking"), caps);
        let b = ansi::encode_rows(&screen(6, "⋯ thinking"), caps);
        let patch = b.patch_from(Some(&a));
        assert!(patch.contains("\x1b[6;1H"), "the status row: {patch:?}");
        for row in 1..=5 {
            assert!(
                !patch.contains(&format!("\x1b[{row};1H")),
                "row {row} did not change: {patch:?}"
            );
        }
        assert!(patch.len() < b.full().len() / 2, "a patch, not a repaint");
    }

    #[test]
    fn a_resize_repaints_everything_rather_than_diffing_a_reflow() {
        let caps = crate::caps::Caps::default();
        let small = ansi::encode_rows(&screen(4, "idle"), caps);
        let big = ansi::encode_rows(&screen(8, "idle"), caps);
        assert_eq!(
            big.patch_from(Some(&small)),
            big.full(),
            "a different size is not a diff"
        );
    }

    #[test]
    fn parsed_terminal_colours_map_background_foreground_and_slots() {
        let bg = (28, 29, 30);
        let fg = (240, 241, 242);
        let slot = (10, 20, 30);
        assert_eq!(
            terminal_colours([
                (4, Some(15), slot),
                (10, None, fg),
                (11, None, bg),
                (4, Some(16), slot),
                (4, None, slot),
                (10, Some(1), slot),
                (11, Some(1), slot),
                (12, None, slot),
            ]),
            (Some(bg), Some(fg), vec![(15, slot)])
        );
    }

    #[test]
    fn missing_terminal_colours_keep_palette_fallbacks() {
        for fallback in [None, Some(Theme::Light)] {
            let (bg, fg, slots) = terminal_colours([]);
            assert_eq!((bg, fg, slots.clone()), (None, None, Vec::new()));
            let palette = palette_from_colours(bg, fg, slots, || fallback);
            let assumed = Palette::assumed(fallback.unwrap_or(Theme::Dark));
            assert_eq!(palette.theme(), assumed.theme());
            assert_eq!(palette.background(), assumed.background());
            assert!(!palette.background_measured());
            assert_eq!(palette.foreground(), None);
            assert_eq!(palette.measured(), 0);
            for n in 0..16 {
                assert_eq!(palette.slot(n), assumed.slot(n));
            }
        }

        let bg = (255, 255, 255);
        let fg = (10, 20, 30);
        let slot = (40, 50, 60);
        let (bg, fg, slots) =
            terminal_colours([(11, None, bg), (10, None, fg), (4, Some(2), slot)]);
        let palette = palette_from_colours(bg, fg, slots, || panic!("background was answered"));
        assert_eq!(palette.theme(), Theme::Light);
        assert_eq!(palette.background(), bg.unwrap());
        assert!(palette.background_measured());
        assert_eq!(palette.foreground(), fg);
        assert_eq!(palette.measured(), 1);
        assert_eq!(palette.slot(2), slot);
        assert_eq!(palette.slot(3), Palette::assumed(Theme::Light).slot(3));
    }

    #[test]
    fn colorfgbg_is_read_as_a_hint_when_the_terminal_will_not_answer() {
        assert_eq!(theme_from_colorfgbg("0;15"), Some(Theme::Light));
        assert_eq!(theme_from_colorfgbg("15;0"), Some(Theme::Dark));
        assert_eq!(theme_from_colorfgbg("0;default;15"), Some(Theme::Light));
        assert_eq!(theme_from_colorfgbg("7"), Some(Theme::Light));
        assert_eq!(theme_from_colorfgbg("8"), Some(Theme::Dark), "bright black");
        assert_eq!(theme_from_colorfgbg(""), None);
        assert_eq!(theme_from_colorfgbg("default;default"), None);
    }

    #[test]
    fn a_white_background_reads_as_light_and_a_dark_one_as_dark() {
        let theme = |(r, g, b): (u8, u8, u8)| {
            let l = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
            if l > 127.5 {
                Theme::Light
            } else {
                Theme::Dark
            }
        };
        assert_eq!(theme((255, 255, 255)), Theme::Light);
        assert_eq!(theme((250, 250, 245)), Theme::Light, "off-white");
        assert_eq!(theme((0, 0, 0)), Theme::Dark);
        assert_eq!(theme((0x1c, 0x1c, 0x1c)), Theme::Dark, "a dark grey");
        // Solarized light and dark, the two that a naive average gets wrong.
        assert_eq!(theme((0xfd, 0xf6, 0xe3)), Theme::Light);
        assert_eq!(theme((0x00, 0x2b, 0x36)), Theme::Dark);
    }

    /// A run of keystrokes is a paste only when a multi-line break is in it —
    /// because multiple lines are the whole of the damage.
    ///
    /// The reverse is what this really pins: **too eager and a fast typist's
    /// `hi<Enter>` or `/quit<Enter>` stops being sent**, which is worse than
    /// the bug. So a run with no newline is never a paste however long it is
    /// (unless it carries a tab inside the text — see
    /// `a_tab_inside_the_text_is_pasted_a_trailing_tab_stays_the_key`), a
    /// single keystroke never is either, and a single line followed by one
    /// trailing newline stays keystrokes so Enter submits.
    #[test]
    fn a_burst_is_a_paste_only_on_a_multi_line_break() {
        let run = |s: &str| is_paste_burst(&s.chars().collect::<Vec<_>>(), true);
        assert!(run("one\ntwo"), "two lines is the case this exists for");
        assert!(run("fn main() {\n    todo!()\n}"), "pasted code");
        assert!(
            run("ab\ncd\n"),
            "two lines with a trailing newline is still a multi-line paste"
        );
        assert!(run("中文\n后文"), "multi-line CJK paste");

        assert!(!run("abc\n"), "single line + trailing newline is Enter");
        assert!(
            !run("/quit\n"),
            "slash command + trailing newline must submit"
        );
        assert!(!run("hello"), "no newline: typing it does no harm");
        assert!(!run("h"), "one keystroke is a keystroke");
        assert!(!run(""), "nothing is nothing");
        assert!(!run("\n\n"), "whitespace alone carries nothing to paste");

        let at_cap = format!("{}\n", "a".repeat(SINGLE_LINE_ENTER_MAX_CHARS));
        let over_cap = format!("{}\n", "a".repeat(SINGLE_LINE_ENTER_MAX_CHARS + 1));
        assert!(!run(&at_cap), "short single line at cap is still Enter");
        assert!(
            run(&over_cap),
            "long single line over cap stays a paste burst to avoid premature submit"
        );
    }

    /// Without a mark on pastes a copied line and its newline look like typing;
    /// they land in the composer rather than being sent.
    #[test]
    fn a_single_line_is_a_paste_where_nothing_marks_pastes() {
        let run = |s: &str| is_paste_burst(&s.chars().collect::<Vec<_>>(), false);
        for line in ["git status\n", "/quit\n", "你好\n", "one\ntwo\n"] {
            assert!(run(line), "{line:?} may be a paste");
        }
        assert!(!run("hello") && !run("\n\n") && !run("h"));
    }

    /// A lone character plus one newline is JetBrains' IME committing a single
    /// candidate. Replaying its Enter would submit the candidate as a message;
    /// keeping it a paste lets `insert_paste` turn it into clean composer text,
    /// same as the multi-candidate runs the IME density rule below protects.
    #[test]
    fn a_lone_character_with_trailing_newline_is_an_ime_commit_not_a_submit() {
        let run = |s: &str| is_paste_burst(&s.chars().collect::<Vec<_>>(), true);
        assert!(run("好\n"), "an IME single-candidate commit");
        assert!(run("a\n"), "the ASCII shape of the same commit");
        // More than one plain ASCII character before the newline is fast
        // typing: submit.
        assert!(!run("ab\n"));
        assert!(!run("abc\n"));
    }

    /// A multi-character candidate is committed the same way — the candidate
    /// followed by Enter — and what says "candidate" is that nobody types
    /// full-width text fast. Replaying that Enter would send `"你好"` as a
    /// message; the shape stays a paste so the candidate only lands in the
    /// composer, as baseline had it.
    #[test]
    fn a_full_width_line_with_trailing_newline_is_an_ime_commit_not_a_submit() {
        let run = |s: &str| is_paste_burst(&s.chars().collect::<Vec<_>>(), true);
        assert!(run("你好\n"), "an IME multi-character candidate");
        assert!(run("ありがとう\n"), "a longer one");
        assert!(
            run("abc你\n"),
            "one composed character anywhere says commit"
        );
        // Plain typing before the newline is untouched: submit.
        assert!(!run("ab\n"));
        assert!(!run("hello world\n"));
    }

    /// A tab inside the text is pasted text: Tab never inserts one in this
    /// composer, so replaying it would operate on the UI instead of landing
    /// the character. A tab at the end of the typed line is this composer's
    /// own key — accept the completion, take the suggestion, cycle the mode —
    /// and a buffered keystroke batch must land it as that operation, not
    /// swallow it into text.
    #[test]
    fn a_tab_inside_the_text_is_pasted_a_trailing_tab_stays_the_key() {
        let run = |s: &str| is_paste_burst(&s.chars().collect::<Vec<_>>(), true);
        assert!(
            run("foo\tbar\n"),
            "pasted single line + Enter with a tab inside"
        );
        assert!(run("foo\tbar"), "and the newline-free shape");
        assert!(run("\tfoo\n"), "tab-indented code is pasted text");
        // A trailing tab is the typed Tab key: accept + Enter must stay
        // keystrokes, buffered batch or not.
        assert!(!run("run the\t\n"), "tab-accept + Enter");
        assert!(!run("\t\n"), "suggestion + Enter");
        assert!(!run("foo\t"), "tab-accept alone");
        // Plain typing is untouched: Enter still submits it.
        assert!(!run("abc\n"));
        assert!(!run("/quit\n"));
    }

    #[test]
    fn a_single_line_with_trailing_newline_is_not_a_paste_burst() {
        let run = |s: &str| is_paste_burst(&s.chars().collect::<Vec<_>>(), true);
        for single_line_enter in ["ab\n", "abc\n", "/quit\n", "hello world\n", "abc   \n"] {
            assert!(
                !run(single_line_enter),
                "{single_line_enter:?} is a single line followed by Enter, not a paste"
            );
        }
        for multi_line_paste in [
            "one\ntwo",
            "ab\ncd\n",
            "one\ntwo\n",
            "fn main() {\n    todo!()\n}",
            "中文\n后文",
            "好的\n可以\n没问题\n",
        ] {
            assert!(
                run(multi_line_paste),
                "{multi_line_paste:?} is a multi-line paste"
            );
        }
    }

    /// The one false positive worth excluding: an IME that commits each
    /// candidate as a character and an Enter.
    ///
    /// It arrives in exactly the shape a paste does — fast, with newlines — and
    /// swallowing it would make Chinese input impossible to submit in
    /// JetBrains' terminal. Told apart by density: three or more lines
    /// averaging a character each is nobody's paste.
    #[test]
    fn an_ime_committing_one_character_per_line_is_not_a_paste() {
        let run = |s: &str| is_paste_burst(&s.chars().collect::<Vec<_>>(), true);
        assert!(!run("好\n的\n吗\n"), "an IME's candidates");
        assert!(!run("a\nb\nc\n"));
        // And the thing it must not take with it: three real lines.
        assert!(run("好的\n可以\n没问题\n"), "three real lines are a paste");
        assert!(run("one\ntwo\nthree"), "and so are these");
    }

    /// What a keystroke contributes to a burst — and what never does.
    ///
    /// Enter is `\n` because that is how a terminal with no bracketed paste
    /// sends a pasted newline; a chord is nothing, because `Ctrl+C` in the
    /// middle of a burst is a person stopping it.
    #[test]
    fn only_a_plain_keystroke_can_be_part_of_a_paste() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        let press = |code, mods| Event::Key(KeyEvent::new(code, mods));
        assert_eq!(
            burst_char(&press(KeyCode::Char('x'), KeyModifiers::NONE)),
            Some('x')
        );
        assert_eq!(
            burst_char(&press(KeyCode::Char('X'), KeyModifiers::SHIFT)),
            Some('X'),
            "shift is how a capital is typed, not a chord"
        );
        assert_eq!(
            burst_char(&press(KeyCode::Enter, KeyModifiers::NONE)),
            Some('\n')
        );
        assert_eq!(
            burst_char(&press(KeyCode::Tab, KeyModifiers::NONE)),
            Some('\t')
        );

        assert_eq!(
            burst_char(&press(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            burst_char(&press(KeyCode::Char('c'), KeyModifiers::ALT)),
            None
        );
        assert_eq!(
            burst_char(&press(KeyCode::Char('c'), KeyModifiers::SUPER)),
            None
        );
        assert_eq!(burst_char(&press(KeyCode::Esc, KeyModifiers::NONE)), None);
        assert_eq!(burst_char(&Event::Resize(80, 24)), None);
        // A release is not a keystroke — Windows sends one after every press,
        // and reading it as a character would double every pasted letter.
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert_eq!(burst_char(&release), None);
    }

    /// The window that tells a typist from a terminal replaying a paste has to
    /// sit between the two, and nearer the fast end.
    ///
    /// Not a tautology: it is the one number in this whole mechanism, and
    /// widening it past a typist's gap is what would break submitting.
    #[test]
    fn the_burst_window_is_well_under_the_gap_between_typed_characters() {
        // 200 words a minute is about 16 characters a second: ~60ms apart.
        let fastest_typist = std::time::Duration::from_millis(60);
        assert!(
            BURST_PENDING * 4 < fastest_typist,
            "the window has to be far enough under a typist's gap that jitter \
             cannot close it: {BURST_PENDING:?} vs {fastest_typist:?}"
        );
        assert!(
            BURST_ACTIVE >= BURST_PENDING,
            "confirming only ever widens it"
        );
    }

    #[test]
    fn a_super_modifier_survives_so_cmd_c_is_not_a_bare_c() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let press = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER);
        let Some(Input::Key(kp)) = from_crossterm(Event::Key(press)) else {
            panic!("a Cmd+C press is a key event");
        };
        assert!(kp.mods.cmd, "the Cmd/Super modifier is kept, not dropped");
        assert_ne!(
            kp.mods,
            Mods::NONE,
            "so the press never falls through to Insert('c')"
        );
    }

    #[test]
    fn crossterm_key_releases_are_dropped_not_doubled() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        let press = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        assert!(from_crossterm(Event::Key(press)).is_some());
        let mut release = press;
        release.kind = KeyEventKind::Release;
        assert!(
            from_crossterm(Event::Key(release)).is_none(),
            "a release must not read as a second press"
        );
    }

    #[test]
    fn a_shift_press_is_told_apart_from_a_press() {
        // Shift-click extends a selection where a plain press starts one; the
        // modifier is only readable here, so it is kept in the `Click`.
        use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 4,
            modifiers: KeyModifiers::SHIFT,
        };
        assert_eq!(
            from_crossterm(Event::Mouse(down)),
            Some(Input::Mouse(Click::ShiftPress, 3, 4))
        );
        down.modifiers = KeyModifiers::NONE;
        assert_eq!(
            from_crossterm(Event::Mouse(down)),
            Some(Input::Mouse(Click::Press, 3, 4))
        );
    }

    /// The last column is given up only on a classic Windows console, the one
    /// that wraps on it; a terminal that honours `?7l` keeps its full width.
    #[test]
    fn only_a_classic_windows_console_gives_up_its_last_column() {
        let full = crate::caps::Caps {
            unicode: true,
            basic_glyphs: false,
            ..crate::caps::Caps::default()
        };
        assert_eq!(edge_margin(full), 0);
        let basic = crate::caps::Caps {
            unicode: false,
            basic_glyphs: true,
            ..crate::caps::Caps::default()
        };
        assert_eq!(edge_margin(basic), u16::from(cfg!(windows)));
    }

    #[test]
    fn the_middle_button_arrives_as_its_own_press() {
        // Pasted with, the way a terminal pastes with it — so it has to reach
        // the screen rather than be dropped as a button nobody reads.
        use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Middle),
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            from_crossterm(Event::Mouse(down)),
            Some(Input::Mouse(Click::MiddlePress, 3, 4))
        );
    }

    #[test]
    fn a_move_arrives_as_a_hover_and_not_as_any_kind_of_press() {
        // The menu follows the pointer off this, and the rest of the UI must not
        // read it as anything that asks for something. A `Moved` translated to
        // `Press` would move the caret on every cell the pointer crossed.
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        let moved = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 7,
            row: 9,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert_eq!(
            from_crossterm(Event::Mouse(moved)),
            Some(Input::Mouse(Click::Hover, 7, 9))
        );
        let mut dragged = moved;
        dragged.kind = MouseEventKind::Drag(MouseButton::Left);
        assert_eq!(
            from_crossterm(Event::Mouse(dragged)),
            Some(Input::Mouse(Click::Drag, 7, 9)),
            "a move with the button held is still a drag, not a hover"
        );
    }

    /// The screen is given back exactly once, whoever gets there first.
    ///
    /// The panic hook and `restore` both call it, and on a crash they both
    /// run: the hook at panic time, `restore` as `Drop` unwinds past it. Two
    /// `dup2`s on a descriptor the first call already closed is how that kind
    /// of safety net becomes its own crash.
    #[test]
    fn the_screen_is_given_back_once_and_only_once() {
        use std::sync::atomic::Ordering;

        // Arming without having entered anything is safe: nothing was taken,
        // so the restore is a few bytes at a stdout the harness is capturing.
        drop(arm_panic_restore());
        assert!(SCREEN_HELD.load(Ordering::SeqCst), "armed");
        emergency_restore();
        assert!(
            !SCREEN_HELD.load(Ordering::SeqCst),
            "the first caller wins the swap"
        );
        // The second is a no-op rather than a second attempt at the same
        // descriptor.
        emergency_restore();
        assert!(!SCREEN_HELD.load(Ordering::SeqCst));
    }

    #[test]
    fn orca_keeps_the_conservative_colour_probe_opt_out() {
        assert!(!probes_colours(Some("orca")));
        assert!(!probes_colours(Some("Orca")));
        for program in ["iTerm.app", "Apple_Terminal", "WezTerm", "ghostty", ""] {
            assert!(probes_colours(Some(program)), "{program}");
        }
        assert!(probes_colours(None));
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_that_reports_no_mouse_starts_without_it_on_both_counts() {
        // HarmonyOS: asked for the mouse, the terminal reports none. The
        // terminal is told off AND the screen holds it off — the hold is what a
        // later re-statement (hover under `/webui`) starts from, and holding it
        // on there took the mouse back and killed selection.
        assert_eq!(
            starting_pointer(true, false),
            (ansi::Pointer::Terminal, false)
        );
        assert_eq!(starting_pointer(true, true), (ansi::Pointer::Buttons, true));
        assert_eq!(
            starting_pointer(false, true),
            (ansi::Pointer::Terminal, false)
        );
    }

    #[test]
    fn the_colour_probe_asks_before_it_writes_anything() {
        let source = include_str!("surface.rs");
        let body = source
            .split("fn query_terminal(")
            .nth(1)
            .expect("this file defines it");
        let body = body.split("\n}\n").next().expect("and it ends");
        assert!(
            body.contains("probes_colours("),
            "the probe writes to the terminal without asking whether this one              can be asked"
        );
    }

    #[test]
    fn native_clipboard_access_excludes_other_threads_until_the_operation_finishes() {
        let guard = windows_clipboard_guard();
        let blocked = std::thread::spawn(|| WINDOWS_CLIPBOARD_ACCESS.try_lock().is_err());
        assert!(blocked.join().unwrap());
        drop(guard);
        std::thread::spawn(|| {
            let _guard = windows_clipboard_guard();
        })
        .join()
        .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_clipboard_helper_payload_is_bounded_by_its_dimensions() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&2_u64.to_le_bytes());
        payload.extend_from_slice(&1_u64.to_le_bytes());
        payload.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            decode_clipboard_rgba(&payload),
            Some((2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]))
        );

        payload.pop();
        assert_eq!(
            decode_clipboard_rgba(&payload),
            None,
            "a truncated or crashed helper cannot become an image"
        );

        let mut impossible = Vec::new();
        impossible.extend_from_slice(&u64::MAX.to_le_bytes());
        impossible.extend_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(decode_clipboard_rgba(&impossible), None);
    }

    /// The freeze this exists for: an owner that never hands over what it put
    /// on the clipboard held the read — and the screen's loop behind it — for
    /// good. The read now gives up, and the child does not outlive it.
    #[cfg(unix)]
    #[test]
    fn a_clipboard_read_that_is_never_answered_gives_up_and_kills_the_child() {
        use super::{read_child_with_limit, ChildRead};
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", "echo $$ > \"$1\"; exec sleep 30", "sh"])
            .arg(&pid_file);
        let started = std::time::Instant::now();
        let read = read_child_with_limit(command, std::time::Duration::from_secs(2));
        assert_eq!(read, ChildRead::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Killed and reaped: the pid names no process any more.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    }

    /// A helper that starts something of its own — a window, a MIME probe —
    /// must not leave it behind when the read gives up.
    ///
    /// The child leads its own group here (`process_group(0)`), which is what
    /// makes the group kill reach the grandchild: a kill aimed at the child
    /// alone would leave the grandchild running, holding on to the clipboard
    /// the next read is about to ask for.
    #[cfg(unix)]
    #[test]
    fn a_clipboard_read_that_gives_up_kills_the_grandchild_too() {
        use super::{read_child_with_limit, ChildRead};
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = std::process::Command::new("sh");
        // The grandchild is a sleep of its own, not the shell's `exec`, so it
        // is a separate process in the same group.
        command.args(["-c", "sleep 30 & echo $! > \"$1\"; exec sleep 30", "sh"]);
        command.arg(&pid_file);
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let read = read_child_with_limit(command, std::time::Duration::from_secs(2));
        assert_eq!(read, ChildRead::TimedOut);
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The grandchild is gone as well: the group was killed, not just the
        // child.
        //
        // "Gone" is read as *not running*, not as *no such pid*: the
        // grandchild is not this process's child, so nobody here reaps it and
        // it can sit as a zombie until the init process gets to it. A zombie
        // is dead, and waiting for the pid to disappear would make this
        // criterion fail at random.
        let mut running = true;
        for _ in 0..50 {
            if !process_is_running(pid) {
                running = false;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!running, "the grandchild outlived the read that gave up");
    }

    /// Whether a process is still running.
    ///
    /// A zombie is not running: it has ended, and only its parent's reap is
    /// outstanding. `kill(pid, 0)` cannot tell the two apart — it succeeds
    /// for a zombie as well — so the state is asked for instead.
    #[cfg(unix)]
    fn process_is_running(pid: libc::pid_t) -> bool {
        let Ok(output) = std::process::Command::new("ps")
            .args(["-o", "state=", "-p", &pid.to_string()])
            .output()
        else {
            // `ps` is not there: fall back to the weaker question.
            return unsafe { libc::kill(pid, 0) } == 0;
        };
        if !output.status.success() {
            // No such process.
            return false;
        }
        let state = String::from_utf8_lossy(&output.stdout);
        !state.trim_start().starts_with('Z')
    }

    #[cfg(unix)]
    #[test]
    fn a_clipboard_read_that_answers_brings_back_all_of_it() {
        use super::{read_child_with_limit, ChildRead};
        let limit = std::time::Duration::from_secs(10);
        let mut text = std::process::Command::new("printf");
        text.arg("复制来的");
        assert_eq!(
            read_child_with_limit(text, limit),
            ChildRead::Done("复制来的".as_bytes().to_vec())
        );
        // Past a pipe's buffer: a screenshot's pixels must not stall the child
        // against a reader that is only watching the clock.
        let mut big = std::process::Command::new("head");
        big.args(["-c", "3000000", "/dev/zero"]);
        assert!(
            matches!(read_child_with_limit(big, limit), ChildRead::Done(bytes) if bytes.len() == 3_000_000)
        );
        let refused = std::process::Command::new("false");
        assert_eq!(read_child_with_limit(refused, limit), ChildRead::Failed);
        let missing = std::process::Command::new("/nonexistent/clipboard-helper");
        assert_eq!(read_child_with_limit(missing, limit), ChildRead::Failed);
    }

    /// One unanswered read stands for the owner, not for that read: the reads
    /// right behind it are not sent to wait out the same limit again, and the
    /// clipboard is asked again once the pause is over.
    #[test]
    fn an_unanswered_read_pauses_the_clipboard_for_a_while() {
        use super::{StallGate, CLIPBOARD_STALL_PAUSE};
        let gate = StallGate::new();
        let at = std::time::Instant::now();
        assert!(!gate.holding(at));
        gate.trip(at);
        assert!(gate.holding(at));
        assert!(gate.holding(at + CLIPBOARD_STALL_PAUSE - std::time::Duration::from_millis(1)));
        assert!(!gate.holding(at + CLIPBOARD_STALL_PAUSE));
    }
}
