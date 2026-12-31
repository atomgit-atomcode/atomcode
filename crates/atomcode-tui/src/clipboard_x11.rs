//! The X11 `CLIPBOARD` selection, read as it arrives.
//!
//! An owner hands a large picture over in pieces, each written only once the
//! one before it has been taken. So the reader sleeps on the connection and
//! never on a clock: a library that looked every 50 ms spent that wait on every
//! piece, and a 4K screenshot in 64 KB pieces ran out of the read's time.

use std::os::fd::{AsRawFd, RawFd};
use std::time::Instant;

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, Property, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

/// Why a selection could not be read: the owner or the connection.
type Failure = Box<dyn std::error::Error>;

/// A connection that can ask for the clipboard, and where the answers land.
pub(super) struct Selection {
    connection: RustConnection,
    window: Window,
    clipboard: Atom,
    property: Atom,
    pieces: Atom,
}

impl Selection {
    /// Over the display this process has, when it has one that answers.
    pub(super) fn open() -> Option<Self> {
        let (connection, screen) = RustConnection::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        Self::on(connection, root).ok()
    }

    fn on(connection: RustConnection, root: Window) -> Result<Self, Failure> {
        let window = connection.generate_id()?;
        connection.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        let atom = |name| atom(&connection, name);
        let (clipboard, property, pieces) = (
            atom("CLIPBOARD")?,
            atom("ATOMCODE_CLIPBOARD")?,
            atom("INCR")?,
        );
        Ok(Self {
            connection,
            window,
            clipboard,
            property,
            pieces,
        })
    }

    /// What the owner keeps under `target`; empty when it keeps nothing there.
    /// An owner that has not finished by `deadline` is a failure, not an empty
    /// clipboard.
    pub(super) fn load(&self, target: &str, deadline: Instant) -> Result<Vec<u8>, Failure> {
        let target = atom(&self.connection, target)?;
        self.connection.convert_selection(
            self.window,
            self.clipboard,
            target,
            self.property,
            CURRENT_TIME,
        )?;
        let mut bytes = Vec::new();
        let mut in_pieces = false;
        loop {
            match self.next_event(deadline)? {
                Event::SelectionNotify(answer) if answer.target == target => {
                    if answer.property == NONE {
                        return Ok(bytes);
                    }
                    let (kind, value) = self.take()?;
                    if kind != self.pieces {
                        return Ok(value);
                    }
                    // Taking the announcement is what asks for the first piece.
                    in_pieces = true;
                }
                Event::PropertyNotify(change)
                    if in_pieces
                        && change.atom == self.property
                        && change.state == Property::NEW_VALUE =>
                {
                    let (_, piece) = self.take()?;
                    if piece.is_empty() {
                        return Ok(bytes);
                    }
                    bytes.extend_from_slice(&piece);
                }
                Event::Error(error) => return Err(format!("{error:?}").into()),
                _ => {}
            }
        }
    }

    /// Take the answer off the window, which tells the owner it was taken.
    fn take(&self) -> Result<(Atom, Vec<u8>), Failure> {
        let answer = self
            .connection
            .get_property(
                true,
                self.window,
                self.property,
                AtomEnum::ANY,
                0,
                u32::MAX / 4,
            )?
            .reply()?;
        Ok((answer.type_, answer.value))
    }

    fn next_event(&self, deadline: Instant) -> Result<Event, Failure> {
        self.connection.flush()?;
        loop {
            if let Some(event) = self.connection.poll_for_event()? {
                return Ok(event);
            }
            wait_for_bytes(self.connection.stream().as_raw_fd(), deadline)?;
        }
    }
}

fn atom(connection: &RustConnection, name: &str) -> Result<Atom, Failure> {
    let answer = connection.intern_atom(false, name.as_bytes())?.reply()?;
    Ok(answer.atom)
}

fn wait_for_bytes(fd: RawFd, deadline: Instant) -> Result<(), Failure> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err("the clipboard's owner did not answer in time".into());
    }
    let mut wait = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // Rounded up, so that the last fraction of a millisecond is slept too.
    let millis = i32::try_from(left.as_millis() + 1).unwrap_or(i32::MAX);
    if unsafe { libc::poll(&mut wait, 1, millis) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;
    use x11rb::protocol::xproto::{PropertyNotifyEvent, SelectionNotifyEvent, Setup};
    use x11rb::rust_connection::DefaultStream;

    /// What the clipboard's owner does when asked for a type.
    #[derive(Clone)]
    enum Owner {
        Whole(Vec<u8>),
        Pieces(Vec<u8>, usize),
        /// Announces pieces and hands over only the first.
        Stops(Vec<u8>),
        Silent,
        Gone,
    }

    /// A selection over an X server that is a thread of this test, whose
    /// clipboard holds `kept`. It speaks only the five requests a read makes.
    fn clipboard(kept: &[(&str, Owner)]) -> Selection {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let kept: HashMap<String, Owner> = kept
            .iter()
            .map(|(name, owner)| (name.to_string(), owner.clone()))
            .collect();
        std::thread::spawn(move || serve(theirs, kept));
        let setup = Setup {
            resource_id_mask: 0xffff,
            maximum_request_length: u16::MAX,
            ..Default::default()
        };
        let (stream, _) = DefaultStream::from_unix_stream(ours).unwrap();
        let connection = RustConnection::for_connected_stream(stream, setup).unwrap();
        Selection::on(connection, 1).unwrap()
    }

    fn serve(mut to: UnixStream, kept: HashMap<String, Owner>) -> Option<()> {
        const FIRST_ATOM: u32 = 100;
        let mut names: Vec<String> = Vec::new();
        let (mut sequence, mut property) = (0u16, None::<(u32, Vec<u8>)>);
        let mut rest: Vec<Vec<u8>> = Vec::new();
        loop {
            let mut head = [0; 4];
            to.read_exact(&mut head).ok()?;
            let length = usize::from(u16::from_ne_bytes([head[2], head[3]])) * 4;
            let mut body = vec![0; length - 4];
            to.read_exact(&mut body).ok()?;
            sequence += 1;
            let word = |at: usize| u32::from_ne_bytes(body[at..at + 4].try_into().unwrap());
            let mut reply = |format: u8, words: [u32; 6], value: &[u8]| {
                let mut out = vec![1, format];
                out.extend(sequence.to_ne_bytes());
                out.extend((value.len().div_ceil(4) as u32).to_ne_bytes());
                out.extend(words.iter().flat_map(|word| word.to_ne_bytes()));
                out.extend(value);
                out.resize(out.len().next_multiple_of(4), 0);
                to.write_all(&out).ok()
            };
            let changed = |atom| {
                <[u8; 32]>::from(PropertyNotifyEvent {
                    response_type: 28,
                    sequence,
                    atom,
                    state: Property::NEW_VALUE,
                    ..Default::default()
                })
            };
            match head[0] {
                // InternAtom
                16 => {
                    let length = usize::from(u16::from_ne_bytes([body[0], body[1]]));
                    let name = String::from_utf8(body[4..4 + length].to_vec()).unwrap();
                    let at = names.iter().position(|known| *known == name);
                    let at = at.unwrap_or_else(|| {
                        names.push(name);
                        names.len() - 1
                    });
                    reply(0, [FIRST_ATOM + at as u32, 0, 0, 0, 0, 0], &[])?;
                }
                // ConvertSelection
                24 => {
                    let (target, landing) = (word(8), word(12));
                    let mut answer = SelectionNotifyEvent {
                        response_type: 31,
                        sequence,
                        target,
                        property: landing,
                        ..Default::default()
                    };
                    let pieces = FIRST_ATOM + names.iter().position(|name| name == "INCR")? as u32;
                    match kept.get(&names[(target - FIRST_ATOM) as usize]) {
                        None => answer.property = NONE,
                        Some(Owner::Whole(all)) => property = Some((target, all.clone())),
                        Some(Owner::Pieces(all, size)) => {
                            property = Some((pieces, vec![0; 4]));
                            rest = all.chunks(*size).map(<[u8]>::to_vec).collect();
                            rest.push(Vec::new());
                        }
                        Some(Owner::Stops(first)) => {
                            property = Some((pieces, vec![0; 4]));
                            rest = vec![first.clone()];
                        }
                        Some(Owner::Silent) => continue,
                        Some(Owner::Gone) => return None,
                    }
                    if answer.property != NONE {
                        to.write_all(&changed(landing)).ok()?;
                    }
                    to.write_all(&<[u8; 32]>::from(answer)).ok()?;
                }
                // GetProperty, which also deletes: the owner's cue to go on.
                20 => {
                    let atom = word(4);
                    let (kind, value) = property.take().unwrap_or_default();
                    reply(8, [kind, 0, value.len() as u32, 0, 0, 0], &value)?;
                    if !rest.is_empty() {
                        property = Some((kind, rest.remove(0)));
                        to.write_all(&changed(atom)).ok()?;
                    }
                }
                _ => {}
            }
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    #[test]
    fn a_picture_comes_over_unchanged_whole_or_in_pieces() {
        let picture: Vec<u8> = (0..100_003u32).map(|n| (n * 7) as u8).collect();
        let selection = clipboard(&[
            ("image/png", Owner::Whole(picture.clone())),
            ("image/bmp", Owner::Pieces(picture.clone(), 4096)),
        ]);
        for target in ["image/png", "image/bmp", "image/png"] {
            assert!(
                selection.load(target, soon()).unwrap() == picture,
                "{target}"
            );
        }
    }

    /// Each piece is taken when it is there. Looking every 50 ms made these
    /// four hundred take twenty seconds.
    #[test]
    fn a_picture_in_many_pieces_does_not_wait_between_them() {
        let picture = vec![9; 400_000];
        let selection = clipboard(&[("image/png", Owner::Pieces(picture.clone(), 1000))]);
        let began = Instant::now();
        assert!(selection.load("image/png", soon()).unwrap() == picture);
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
    }

    /// "Nothing under that name" is an answer; silence, half a picture and a
    /// closed connection are not.
    #[test]
    fn an_owner_that_does_not_finish_is_not_an_empty_clipboard() {
        let selection = clipboard(&[
            ("image/png", Owner::Silent),
            ("image/bmp", Owner::Stops(vec![1; 10])),
            ("image/gif", Owner::Gone),
        ]);
        assert!(selection.load("image/webp", soon()).unwrap().is_empty());
        for target in ["image/png", "image/bmp"] {
            let began = Instant::now();
            let deadline = began + Duration::from_millis(80);
            assert!(selection.load(target, deadline).is_err(), "{target}");
            assert!(began.elapsed() >= Duration::from_millis(80), "{target}");
        }
        assert!(selection.load("image/gif", soon()).is_err());
    }
}
