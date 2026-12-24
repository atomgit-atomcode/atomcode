//! Keep AppKit on the clipboard helper's main thread. Reuse one child for
//! hints so an idle composer neither launches a process every 1.5 seconds nor
//! asks the clipboard owner to render a screenshot. Explicit pastes keep
//! their own helper and timeout.

use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{StallGate, CLIPBOARD_HELPER_ENV, CLIPBOARD_STALL};

#[derive(Default)]
pub(super) struct ImageMarks {
    probe: Mutex<Option<Probe>>,
    // Failure to check a hint must never disable Ctrl+V.
    stalled: StallGate,
}

impl ImageMarks {
    pub(super) fn unavailable(&self) -> bool {
        self.stalled.holding(Instant::now())
    }

    pub(super) fn read(&self) -> Option<u64> {
        let mut probe = self.probe.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        if CLIPBOARD_STALL.holding(now) || self.stalled.holding(now) {
            return None;
        }
        let result = match probe.as_mut() {
            Some(active) => active.query(),
            None => Probe::start().and_then(|new| probe.insert(new).query()),
        };
        match result {
            Ok(mark) => mark,
            Err(_) => {
                self.stalled.trip(Instant::now());
                *probe = None;
                None
            }
        }
    }
}

struct Probe {
    child: Child,
    pipe: UnixStream,
}

impl Probe {
    fn start() -> io::Result<Self> {
        Self::spawn(Command::new(std::env::current_exe()?).env(CLIPBOARD_HELPER_ENV, "image-mark"))
    }

    fn spawn(command: &mut Command) -> io::Result<Self> {
        let (pipe, peer) = UnixStream::pair()?;
        let timeout = Some(Duration::from_millis(500));
        pipe.set_read_timeout(timeout)?;
        pipe.set_write_timeout(timeout)?;
        let child = command
            .stdin(OwnedFd::from(peer.try_clone()?))
            .stdout(OwnedFd::from(peer))
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self { child, pipe })
    }

    fn query(&mut self) -> io::Result<Option<u64>> {
        self.pipe.write_all(b"?")?;
        let mut bytes = [0; 8];
        self.pipe.read_exact(&mut bytes)?;
        let mark = u64::from_le_bytes(bytes);
        Ok((mark != 0).then_some(mark))
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One change counter per request, zero when no supported image is advertised.
/// EOF also stops the helper if the parent exits without dropping the terminal.
pub(super) fn serve() -> io::Result<()> {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::ns_string;

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut request = [0];
    while !input.is_terminal() && input.read(&mut request)? == 1 && request == *b"?" {
        let mark = objc2::rc::autoreleasepool(|_| {
            let board = NSPasteboard::generalPasteboard();
            let before = board.changeCount();
            let types = board.types()?;
            let image = types.containsObject(ns_string!("public.png"))
                || types.containsObject(ns_string!("public.tiff"))
                || types.containsObject(ns_string!("public.jpeg"));
            (image && board.changeCount() == before).then_some(before as u64)
        });
        output.write_all(&mark.unwrap_or_default().to_le_bytes())?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_hint_helper_answers_repeatedly_and_a_stall_only_pauses_hints() {
        // No access to the real pasteboard. Reply "no image", then mark 7,
        // then hang to exercise the socket timeout and cleanup.
        let script = r#"
            read -rn 1 key && printf '\000\000\000\000\000\000\000\000'
            read -rn 1 key && printf '\007\000\000\000\000\000\000\000'
            exec /bin/sleep 30
        "#;
        let probe = Probe::spawn(Command::new("/bin/bash").args(["-c", script])).unwrap();
        let marks = ImageMarks {
            probe: Mutex::new(Some(probe)),
            ..Default::default()
        };
        assert_eq!(marks.read(), None);
        assert_eq!(marks.read(), Some(7));
        assert_eq!(marks.read(), None);
        assert!(marks.probe.lock().unwrap().is_none());
        assert!(marks.unavailable());
        assert!(!CLIPBOARD_STALL.holding(Instant::now()));
    }
}
