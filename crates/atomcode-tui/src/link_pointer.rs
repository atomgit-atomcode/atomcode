//! OSC 22 link feedback, restricted to terminals with known shape semantics.
use std::io::{self, Write};
use std::sync::atomic::{AtomicU8, Ordering};

use super::{Click, Input};
use crate::frame::Frame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminalKind {
    Unsupported = 0,
    Kitty = 1,
    Ghostty = 2,
    Cmux = 3,
}

pub(super) fn supported(program: &str, term: &str, kitty: bool, multiplexed: bool) -> TerminalKind {
    if multiplexed || term.starts_with("tmux") || term.starts_with("screen") {
        TerminalKind::Unsupported
    } else if program.eq_ignore_ascii_case("ghostty") || term == "xterm-ghostty" {
        TerminalKind::Ghostty
    } else if program.eq_ignore_ascii_case("kitty") || term == "xterm-kitty" || kitty {
        TerminalKind::Kitty
    } else {
        TerminalKind::Unsupported
    }
}

pub(super) fn detect() -> TerminalKind {
    let terminal = supported(
        &std::env::var("TERM_PROGRAM").unwrap_or_default(),
        &std::env::var("TERM").unwrap_or_default(),
        std::env::var_os("KITTY_WINDOW_ID").is_some(),
        ["TMUX", "STY", "ZELLIJ"]
            .iter()
            .any(|key| std::env::var_os(key).is_some()),
    );
    embedded_kind(terminal, std::env::var_os("CMUX_WORKSPACE_ID").is_some())
}

fn embedded_kind(terminal: TerminalKind, cmux: bool) -> TerminalKind {
    if terminal == TerminalKind::Ghostty && cmux {
        TerminalKind::Cmux
    } else {
        terminal
    }
}

// Shared with panic and signal cleanup, which must not lock the hover state.
pub(super) static POINTER: LinkPointer = LinkPointer::new();

pub(super) struct LinkPointer {
    terminal: AtomicU8,
    // 0: untouched/restored, 1: default arrow, 2: hand, 3: uncertain write.
    state: AtomicU8,
}

impl LinkPointer {
    const fn new() -> Self {
        Self {
            terminal: AtomicU8::new(0),
            state: AtomicU8::new(0),
        }
    }
    pub(super) fn configure(&self, terminal: TerminalKind) {
        self.terminal.store(terminal as u8, Ordering::Relaxed);
    }
    pub(super) fn enabled(&self) -> bool {
        self.terminal.load(Ordering::Relaxed) != 0
    }
    pub(super) fn update(&self, writer: &mut impl Write, over_link: bool) -> io::Result<()> {
        if !self.enabled() {
            return Ok(());
        }
        let previous = self.state.load(Ordering::Relaxed);
        let next = if over_link { 2 } else { 1 };
        if previous == next || (previous == 0 && !over_link) {
            return Ok(());
        }
        // Arm cleanup before writing; a failed flush must leave it armed.
        self.state.store(3, Ordering::Relaxed);
        writer.write_all(if over_link {
            b"\x1b]22;pointer\x1b\\"
        } else {
            b"\x1b]22;default\x1b\\"
        })?;
        writer.flush()?;
        self.state.store(next, Ordering::Relaxed);
        Ok(())
    }
    pub(super) fn restore_bytes(&self) -> &'static [u8] {
        if self.state.load(Ordering::Relaxed) == 0 {
            return b"";
        }
        match self.terminal.load(Ordering::Relaxed) {
            1 => b"\x1b]22;\x1b\\",
            2 | 3 => b"\x1b]22;text\x1b\\",
            _ => b"",
        }
    }

    /// cmux's AppKit cursor can be reset while its last shape remains cached.
    /// A default/pointer pair re-arms that cache on motion within a link. Emit
    /// both in one write so this does not require a text repaint or a timer.
    pub(super) fn update_after_motion(
        &self,
        writer: &mut impl Write,
        over_link: bool,
    ) -> io::Result<()> {
        if self.terminal.load(Ordering::Relaxed) == TerminalKind::Cmux as u8
            && over_link
            && self.state.load(Ordering::Relaxed) == 2
        {
            self.state.store(3, Ordering::Relaxed);
            writer.write_all(b"\x1b]22;default\x1b\\\x1b]22;pointer\x1b\\")?;
            writer.flush()?;
            self.state.store(2, Ordering::Relaxed);
            Ok(())
        } else {
            self.update(writer, over_link)
        }
    }
    /// Repaint and mouse-mode recovery can invalidate AppKit's visible cursor
    /// without another cell-motion event. Re-arm cmux only after those writes;
    /// ordinary unchanged frames retain the cheap cached update.
    pub(super) fn update_after_terminal_write(
        &self,
        writer: &mut impl Write,
        over_link: bool,
    ) -> io::Result<()> {
        self.update_after_motion(writer, over_link)
    }

    pub(super) fn restore(&self, writer: &mut impl Write) -> io::Result<()> {
        let bytes = self.restore_bytes();
        if bytes.is_empty() {
            return Ok(());
        }
        writer.write_all(bytes)?;
        writer.flush()?;
        self.state.store(0, Ordering::Relaxed);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct LinkHover {
    position: Option<(u16, u16)>,
    frame: Option<Frame>,
}

impl LinkHover {
    pub(super) fn clear(&mut self) {
        self.position = None;
    }
    pub(super) fn observe(&mut self, input: &Input) -> bool {
        let previous = self.target();
        match input {
            Input::Mouse(
                Click::Hover | Click::Release | Click::WheelUp | Click::WheelDown,
                x,
                y,
            ) => self.position = Some((*x, *y)),
            Input::Resize(..) => {
                self.clear();
                self.frame = None;
            }
            Input::Mouse(..) | Input::Focus(false) => self.clear(),
            _ => {}
        }
        previous != self.target()
    }
    pub(super) fn paint(&mut self, frame: &Frame) {
        self.frame = Some(frame.clone());
    }
    fn target(&self) -> Option<(u16, std::sync::Arc<str>)> {
        let (x, y) = self.position?;
        let url = self.frame.as_ref()?.link_at(x, y)?;
        (!url.bytes().any(|b| b < 0x20 || b == 0x7f)).then_some((y, url))
    }

    pub(super) fn over_link(&self) -> bool {
        self.target().is_some()
    }

    pub(super) fn underline(&self, frame: &Frame) -> Option<Frame> {
        let (y, url) = self.target()?;
        let mut frame = frame.clone();
        for part in &mut frame.parts {
            if !(part.rect.y..part.rect.bottom()).contains(&y) {
                continue;
            }
            let row = usize::from(y - part.rect.y);
            let has_link = |line: &crate::frame::Line| {
                line.spans
                    .iter()
                    .any(|span| span.link.as_ref() == Some(&url))
            };
            if !part.lines.get(row).is_some_and(has_link) {
                continue;
            }
            let start = part.lines[..row]
                .iter()
                .rposition(|line| !has_link(line))
                .map_or(0, |index| index + 1);
            for line in part.lines[start..]
                .iter_mut()
                .take_while(|line| has_link(line))
            {
                for span in &mut line.spans {
                    if span.link.as_ref() == Some(&url) {
                        span.style = span.style.underline();
                    }
                }
            }
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Line, Rect, Span, Style};

    fn frame(linked: bool) -> Frame {
        let mut f = Frame::new(30, 3);
        f.place(
            "link",
            Rect::new(0, 0, 30, 1),
            vec![Line::from_spans(vec![if linked {
                Span::linked("link", Style::new(), "https://example.com")
            } else {
                Span::raw("text")
            }])],
        );
        f
    }

    #[test]
    fn only_known_direct_terminals_are_enabled() {
        assert_eq!(
            supported("ghostty", "xterm-256color", false, false),
            TerminalKind::Ghostty
        );
        assert_eq!(
            supported("", "xterm-kitty", false, false),
            TerminalKind::Kitty
        );
        assert_eq!(
            supported("iTerm.app", "xterm-256color", false, false),
            TerminalKind::Unsupported
        );
        for term in ["tmux-256color", "screen-256color"] {
            assert_eq!(
                supported("ghostty", term, true, false),
                TerminalKind::Unsupported
            );
        }
        assert_eq!(
            supported("ghostty", "xterm-256color", false, true),
            TerminalKind::Unsupported
        );
    }

    #[test]
    fn cmux_requires_ghostty_detection_and_does_not_bypass_multiplexers() {
        assert_eq!(
            embedded_kind(TerminalKind::Ghostty, true),
            TerminalKind::Cmux
        );
        assert_eq!(
            embedded_kind(TerminalKind::Ghostty, false),
            TerminalKind::Ghostty
        );
        assert_eq!(
            embedded_kind(TerminalKind::Unsupported, true),
            TerminalKind::Unsupported
        );
        assert_eq!(
            embedded_kind(supported("ghostty", "tmux-256color", false, true), true),
            TerminalKind::Unsupported
        );
    }

    #[test]
    fn cmux_terminal_writes_rearm_without_motion_and_stop_after_leaving_link() {
        for terminal in [
            TerminalKind::Cmux,
            TerminalKind::Ghostty,
            TerminalKind::Kitty,
        ] {
            let pointer = LinkPointer::new();
            pointer.configure(terminal);
            let mut bytes = Vec::new();
            pointer.update(&mut bytes, true).unwrap();
            bytes.clear();
            pointer
                .update_after_terminal_write(&mut bytes, true)
                .unwrap();
            if terminal == TerminalKind::Cmux {
                assert_eq!(bytes, b"\x1b]22;default\x1b\\\x1b]22;pointer\x1b\\");
            } else {
                assert!(bytes.is_empty());
            }
            bytes.clear();
            pointer
                .update_after_terminal_write(&mut bytes, false)
                .unwrap();
            assert_eq!(bytes, b"\x1b]22;default\x1b\\");
            bytes.clear();
            pointer
                .update_after_terminal_write(&mut bytes, false)
                .unwrap();
            assert!(bytes.is_empty());
        }
    }

    #[test]
    fn cmux_motion_rearms_a_native_cursor_that_was_reset_without_a_shape_change() {
        #[derive(Default)]
        struct NativeCursor {
            applied_hand: bool,
            visible_hand: bool,
            bytes: Vec<u8>,
        }
        impl Write for NativeCursor {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.bytes.extend_from_slice(bytes);
                let text = String::from_utf8_lossy(bytes);
                if text.contains("22;default") {
                    self.applied_hand = false;
                    self.visible_hand = false;
                }
                if text.contains("22;pointer") && !self.applied_hand {
                    self.applied_hand = true;
                    self.visible_hand = true;
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let p = LinkPointer::new();
        p.configure(TerminalKind::Cmux);
        let mut native = NativeCursor::default();
        for _ in 0..3 {
            native.visible_hand = false;
            p.update_after_motion(&mut native, true).unwrap();
            assert!(native.visible_hand);
            let len = native.bytes.len();
            p.update(&mut native, true).unwrap();
            assert_eq!(native.bytes.len(), len, "repaints do not re-arm the cursor");
            // An AppKit reset following a repaint or DECSET happens without
            // cell motion; the surface must explicitly re-arm on that path.
            native.visible_hand = false;
            p.update_after_terminal_write(&mut native, true).unwrap();
            assert!(native.visible_hand);
        }
        p.update_after_motion(&mut native, false).unwrap();
        assert!(!native.visible_hand);
        p.restore(&mut native).unwrap();
        assert!(native.bytes.ends_with(b"\x1b]22;text\x1b\\"));
    }
    #[test]
    fn shapes_change_once_and_cleanup_releases_each_terminal() {
        for (kind, restore) in [
            (TerminalKind::Kitty, "\x1b]22;\x1b\\"),
            (TerminalKind::Ghostty, "\x1b]22;text\x1b\\"),
        ] {
            let p = LinkPointer::new();
            p.configure(kind);
            let mut out = Vec::new();
            p.update(&mut out, false).unwrap();
            assert!(out.is_empty());
            p.update(&mut out, true).unwrap();
            p.update(&mut out, true).unwrap();
            p.update(&mut out, false).unwrap();
            p.restore(&mut out).unwrap();
            p.restore(&mut out).unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("\x1b]22;pointer\x1b\\\x1b]22;default\x1b\\{restore}")
            );
        }
    }
    #[test]
    fn hover_tracks_the_painted_link_and_invalidates_on_handoffs() {
        let mut hover = LinkHover::default();
        hover.paint(&frame(true));
        hover.observe(&Input::Mouse(Click::Hover, 1, 0));
        assert!(hover.over_link());
        hover.paint(&frame(false));
        assert!(!hover.over_link());
        for event in [
            Input::Focus(false),
            Input::Resize(10, 10),
            Input::Mouse(Click::Drag, 1, 0),
            Input::Mouse(Click::Press, 1, 0),
        ] {
            hover.paint(&frame(true));
            hover.observe(&Input::Mouse(Click::Hover, 1, 0));
            hover.observe(&event);
            assert!(!hover.over_link());
        }
    }

    #[test]
    fn hover_underlines_only_the_active_link_and_clears_on_exit() {
        let mut frame = frame(true);
        let part = &mut frame.parts[0];
        part.rect.h = 3;
        let wrapped = part.lines[0].clone();
        part.lines.push(wrapped);
        part.lines.push(Line::from_spans(vec![Span::linked(
            "other",
            Style::new(),
            "https://example.org",
        )]));

        let mut hover = LinkHover::default();
        hover.paint(&frame);
        assert!(hover.observe(&Input::Mouse(Click::Hover, 1, 0)));
        assert!(!hover.observe(&Input::Mouse(Click::Hover, 2, 0)));
        let decorated = hover.underline(&frame).unwrap();
        assert!(decorated.parts[0].lines[0].spans[0].style.underline);
        assert!(decorated.parts[0].lines[1].spans[0].style.underline);
        assert!(!decorated.parts[0].lines[2].spans[0].style.underline);
        assert!(!frame.parts[0].lines[0].spans[0].style.underline);
        assert!(hover.observe(&Input::Mouse(Click::Hover, 9, 0)));
        assert!(hover.underline(&frame).is_none());
    }

    #[test]
    fn a_selected_link_keeps_hover_feedback_across_repaints() {
        let mut painted = frame(true);
        let mut hover = LinkHover::default();
        hover.observe(&Input::Mouse(Click::Hover, 1, 0));
        hover.paint(&painted);
        assert!(hover.over_link());
        painted.highlight(&crate::moment::Selection {
            anchor: (1, 0),
            head: (2, 0),
        });
        hover.paint(&painted);
        for x in 0..4 {
            hover.observe(&Input::Mouse(Click::Hover, x, 0));
            assert!(
                hover.over_link(),
                "link metadata survives each split at x={x}"
            );
        }
        hover.observe(&Input::Mouse(Click::Hover, 4, 0));
        assert!(!hover.over_link());
    }

    #[test]
    fn failed_cmux_rearming_keeps_cleanup_armed() {
        struct NoFlush;
        impl Write for NoFlush {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush failed"))
            }
        }
        let p = LinkPointer::new();
        p.configure(TerminalKind::Cmux);
        p.update(&mut Vec::new(), true).unwrap();
        assert!(p.update_after_motion(&mut NoFlush, true).is_err());
        assert_eq!(p.restore_bytes(), b"\x1b]22;text\x1b\\");
        let mut out = Vec::new();
        p.update_after_motion(&mut out, true).unwrap();
        assert_eq!(out, b"\x1b]22;pointer\x1b\\");
        p.restore(&mut out).unwrap();
        assert!(p.restore_bytes().is_empty());
    }
    #[test]
    fn unsupported_terminals_emit_nothing() {
        let p = LinkPointer::new();
        let mut out = Vec::new();
        p.update(&mut out, true).unwrap();
        p.restore(&mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn a_link_covered_by_a_panel_or_removed_by_resize_is_not_pointed_at() {
        let mut hover = LinkHover::default();
        let mut covered = frame(true);
        covered.place("panel", Rect::new(0, 0, 30, 1), vec![Line::raw("menu")]);
        hover.observe(&Input::Mouse(Click::Hover, 1, 0));
        hover.paint(&covered);
        assert!(!hover.over_link());
        hover.paint(&frame(true));
        assert!(hover.over_link());
        hover.observe(&Input::Resize(10, 10));
        hover.observe(&Input::Mouse(Click::Hover, 1, 0));
        assert!(!hover.over_link());
        hover.paint(&frame(true));
        assert!(hover.over_link());
    }

    #[test]
    fn a_failed_flush_is_retried_and_cleanup_stays_armed() {
        struct NoFlush(Vec<u8>);
        impl Write for NoFlush {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush"))
            }
        }
        let p = LinkPointer::new();
        p.configure(TerminalKind::Ghostty);
        let mut writer = NoFlush(Vec::new());
        assert!(p.update(&mut writer, true).is_err());
        assert!(p.update(&mut writer, true).is_err());
        assert_eq!(writer.0, b"\x1b]22;pointer\x1b\\\x1b]22;pointer\x1b\\");
        let mut out = Vec::new();
        p.restore(&mut out).unwrap();
        assert_eq!(out, b"\x1b]22;text\x1b\\");
    }

    #[test]
    fn failed_writes_keep_cleanup_armed() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("broken"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("broken"))
            }
        }
        let p = LinkPointer::new();
        p.configure(TerminalKind::Kitty);
        assert!(p.update(&mut Broken, true).is_err());
        assert!(p.restore(&mut Broken).is_err());
        let mut out = Vec::new();
        p.restore(&mut out).unwrap();
        assert_eq!(out, b"\x1b]22;\x1b\\");
        assert!(p.restore_bytes().is_empty());
    }
}
