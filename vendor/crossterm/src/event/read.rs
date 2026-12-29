use std::{collections::vec_deque::VecDeque, io, time::Duration};

#[cfg(unix)]
use crate::event::source::unix::UnixInternalEventSource;
#[cfg(windows)]
use crate::event::source::windows::WindowsEventSource;
#[cfg(feature = "event-stream")]
use crate::event::sys::Waker;
use crate::event::{filter::Filter, source::EventSource, timeout::PollTimeout, InternalEvent};
#[cfg(unix)]
use std::{sync::Arc, time::Instant};

#[cfg(unix)]
type ColorReply = (u8, Option<u8>, (u8, u8, u8));

#[cfg(unix)]
#[derive(Debug, Default)]
pub(crate) struct Replies {
    colors: Vec<ColorReply>,
    kitty: Option<bool>,
    probe_kitty: bool,
}

#[cfg(unix)]
impl Replies {
    fn complete(&self) -> bool {
        self.colors.len() == 18 && (!self.probe_kitty || self.kitty.is_some())
    }

    pub(crate) fn record(&mut self, event: &InternalEvent) {
        if self.complete() {
            return;
        }
        match *event {
            InternalEvent::KittyGraphics(supported) if self.probe_kitty => {
                self.kitty = Some(supported)
            }
            InternalEvent::TerminalColor(kind, slot, rgb) => {
                let entry = (kind, slot, rgb);
                if let Some(value) = self
                    .colors
                    .iter_mut()
                    .find(|(k, s, _)| *k == kind && *s == slot)
                {
                    *value = entry;
                } else {
                    self.colors.push(entry);
                }
            }
            _ => {}
        }
    }
}

/// Replies collected by the existing event parser after an initial silence.
#[cfg(unix)]
pub struct PendingCapabilities {
    deadline: Instant,
    replies: Arc<parking_lot::Mutex<Replies>>,
}

#[cfg(unix)]
impl PendingCapabilities {
    /// Absolute end of the original query budget.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Take the replies received so far without reading or waiting on the tty.
    pub fn finish(self) -> (Vec<ColorReply>, bool) {
        let mut replies = self.replies.lock();
        (
            std::mem::take(&mut replies.colors),
            replies.kitty.unwrap_or(false),
        )
    }
}

/// Can be used to read `InternalEvent`s.
pub(crate) struct InternalEventReader {
    events: VecDeque<InternalEvent>,
    source: Option<Box<dyn EventSource>>,
    skipped_events: Vec<InternalEvent>,
}

impl Default for InternalEventReader {
    fn default() -> Self {
        #[cfg(windows)]
        let source = WindowsEventSource::new();
        #[cfg(unix)]
        let source = UnixInternalEventSource::new();

        let source = source.ok().map(|x| Box::new(x) as Box<dyn EventSource>);

        InternalEventReader {
            source,
            events: VecDeque::with_capacity(32),
            skipped_events: Vec::with_capacity(32),
        }
    }
}

impl InternalEventReader {
    #[cfg(unix)]
    pub(crate) fn query_colors(
        &mut self,
        timeout: Duration,
        initial: Duration,
        probe_kitty: bool,
        send: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<(Vec<ColorReply>, bool, Option<PendingCapabilities>)> {
        struct Colors;
        impl Filter for Colors {
            fn eval(&self, event: &InternalEvent) -> bool {
                matches!(
                    event,
                    InternalEvent::TerminalColor(..) | InternalEvent::KittyGraphics(_)
                )
            }
        }
        let source = self.source.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "terminal input unavailable")
        })?;
        if let Some(parser) = source.parser() {
            parser.late = None;
        }
        let start = Instant::now();
        let deadline = start + timeout;
        let mut until = start + initial.min(timeout);
        send()?;
        let mut replies = Replies {
            probe_kitty,
            ..Replies::default()
        };
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || !self.poll(Some(left), &Colors)? {
                if until < deadline && Instant::now() < deadline {
                    if let Some(parser) = self.source.as_mut().and_then(|s| s.parser()) {
                        if parser.reply_started() {
                            until = deadline;
                            continue;
                        }
                        let replies = Arc::new(parking_lot::Mutex::new(replies));
                        parser.late = Some((deadline, Arc::downgrade(&replies)));
                        return Ok((
                            Vec::new(),
                            false,
                            Some(PendingCapabilities { deadline, replies }),
                        ));
                    }
                }
                break;
            }
            replies.record(&self.read(&Colors)?);
            until = deadline;
            if replies.complete() {
                break;
            }
        }
        Ok((replies.colors, replies.kitty.unwrap_or(false), None))
    }

    /// Returns a `Waker` allowing to wake/force the `poll` method to return `Ok(false)`.
    #[cfg(feature = "event-stream")]
    pub(crate) fn waker(&self) -> Waker {
        self.source.as_ref().expect("reader source not set").waker()
    }

    pub(crate) fn poll<F>(&mut self, timeout: Option<Duration>, filter: &F) -> io::Result<bool>
    where
        F: Filter,
    {
        for event in &self.events {
            if filter.eval(event) {
                return Ok(true);
            }
        }

        let event_source = match self.source.as_mut() {
            Some(source) => source,
            None => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "Failed to initialize input reader",
                ))
            }
        };

        let poll_timeout = PollTimeout::new(timeout);

        loop {
            let maybe_event = match event_source.try_read(poll_timeout.leftover()) {
                Ok(None) => None,
                Ok(Some(event)) => {
                    if filter.eval(&event) {
                        Some(event)
                    } else {
                        #[cfg(unix)]
                        let discard = matches!(
                            event,
                            InternalEvent::TerminalColor(..) | InternalEvent::KittyGraphics(_)
                        );
                        #[cfg(not(unix))]
                        let discard = false;
                        if !discard {
                            self.skipped_events.push(event);
                        }
                        None
                    }
                }
                Err(e) => {
                    self.events.extend(self.skipped_events.drain(..));
                    if e.kind() == io::ErrorKind::Interrupted {
                        return Ok(false);
                    }

                    return Err(e);
                }
            };

            if poll_timeout.elapsed() || maybe_event.is_some() {
                self.events.extend(self.skipped_events.drain(..));

                if let Some(event) = maybe_event {
                    self.events.push_front(event);
                    return Ok(true);
                }

                return Ok(false);
            }
        }
    }

    pub(crate) fn read<F>(&mut self, filter: &F) -> io::Result<InternalEvent>
    where
        F: Filter,
    {
        let mut skipped_events = VecDeque::new();

        loop {
            while let Some(event) = self.events.pop_front() {
                if filter.eval(&event) {
                    while let Some(event) = skipped_events.pop_front() {
                        self.events.push_back(event);
                    }

                    return Ok(event);
                } else {
                    // We can not directly write events back to `self.events`.
                    // If we did, we would put our self's into an endless loop
                    // that would enqueue -> dequeue -> enqueue etc.
                    // This happens because `poll` in this function will always return true if there are events in it's.
                    // And because we just put the non-fulfilling event there this is going to be the case.
                    // Instead we can store them into the temporary buffer,
                    // and then when the filter is fulfilled write all events back in order.
                    skipped_events.push_back(event);
                }
            }

            let _ = self.poll(None, filter)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::{collections::VecDeque, time::Duration};

    #[cfg(unix)]
    use super::super::filter::CursorPositionFilter;
    use super::{super::Event, EventSource, Filter, InternalEvent, InternalEventReader};

    #[derive(Debug, Clone)]
    pub(crate) struct InternalEventFilter;

    impl Filter for InternalEventFilter {
        fn eval(&self, _: &InternalEvent) -> bool {
            true
        }
    }

    #[test]
    fn test_poll_fails_without_event_source() {
        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: None,
            skipped_events: Vec::with_capacity(32),
        };

        assert!(reader.poll(None, &InternalEventFilter).is_err());
        assert!(reader
            .poll(Some(Duration::from_secs(0)), &InternalEventFilter)
            .is_err());
        assert!(reader
            .poll(Some(Duration::from_secs(10)), &InternalEventFilter)
            .is_err());
    }

    #[test]
    fn test_poll_returns_true_for_matching_event_in_queue_at_front() {
        let mut reader = InternalEventReader {
            events: vec![InternalEvent::Event(Event::Resize(10, 10))].into(),
            source: None,
            skipped_events: Vec::with_capacity(32),
        };

        assert!(reader.poll(None, &InternalEventFilter).unwrap());
    }

    #[test]
    #[cfg(unix)]
    fn test_poll_returns_true_for_matching_event_in_queue_at_back() {
        let mut reader = InternalEventReader {
            events: vec![
                InternalEvent::Event(Event::Resize(10, 10)),
                InternalEvent::CursorPosition(10, 20),
            ]
            .into(),
            source: None,
            skipped_events: Vec::with_capacity(32),
        };

        assert!(reader.poll(None, &CursorPositionFilter).unwrap());
    }

    #[test]
    fn test_read_returns_matching_event_in_queue_at_front() {
        const EVENT: InternalEvent = InternalEvent::Event(Event::Resize(10, 10));

        let mut reader = InternalEventReader {
            events: vec![EVENT].into(),
            source: None,
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
    }

    #[test]
    #[cfg(unix)]
    fn test_read_returns_matching_event_in_queue_at_back() {
        const CURSOR_EVENT: InternalEvent = InternalEvent::CursorPosition(10, 20);

        let mut reader = InternalEventReader {
            events: vec![InternalEvent::Event(Event::Resize(10, 10)), CURSOR_EVENT].into(),
            source: None,
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&CursorPositionFilter).unwrap(), CURSOR_EVENT);
    }

    #[test]
    #[cfg(unix)]
    fn test_read_does_not_consume_skipped_event() {
        const SKIPPED_EVENT: InternalEvent = InternalEvent::Event(Event::Resize(10, 10));
        const CURSOR_EVENT: InternalEvent = InternalEvent::CursorPosition(10, 20);

        let mut reader = InternalEventReader {
            events: vec![SKIPPED_EVENT, CURSOR_EVENT].into(),
            source: None,
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&CursorPositionFilter).unwrap(), CURSOR_EVENT);
        assert_eq!(reader.read(&InternalEventFilter).unwrap(), SKIPPED_EVENT);
    }

    #[test]
    fn test_poll_timeouts_if_source_has_no_events() {
        let source = FakeSource::default();

        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(source)),
            skipped_events: Vec::with_capacity(32),
        };

        assert!(!reader
            .poll(Some(Duration::from_secs(0)), &InternalEventFilter)
            .unwrap());
    }

    #[test]
    fn test_poll_returns_true_if_source_has_at_least_one_event() {
        let source = FakeSource::with_events(&[InternalEvent::Event(Event::Resize(10, 10))]);

        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(source)),
            skipped_events: Vec::with_capacity(32),
        };

        assert!(reader.poll(None, &InternalEventFilter).unwrap());
        assert!(reader
            .poll(Some(Duration::from_secs(0)), &InternalEventFilter)
            .unwrap());
    }

    #[test]
    fn test_reads_returns_event_if_source_has_at_least_one_event() {
        const EVENT: InternalEvent = InternalEvent::Event(Event::Resize(10, 10));

        let source = FakeSource::with_events(&[EVENT]);

        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(source)),
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
    }

    #[test]
    fn test_read_returns_events_if_source_has_events() {
        const EVENT: InternalEvent = InternalEvent::Event(Event::Resize(10, 10));

        let source = FakeSource::with_events(&[EVENT, EVENT, EVENT]);

        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(source)),
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
    }

    #[test]
    fn test_poll_returns_false_after_all_source_events_are_consumed() {
        const EVENT: InternalEvent = InternalEvent::Event(Event::Resize(10, 10));

        let source = FakeSource::with_events(&[EVENT, EVENT, EVENT]);

        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(source)),
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
        assert!(!reader
            .poll(Some(Duration::from_secs(0)), &InternalEventFilter)
            .unwrap());
    }

    #[test]
    fn test_poll_propagates_error() {
        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(FakeSource::new(&[]))),
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(
            reader
                .poll(Some(Duration::from_secs(0)), &InternalEventFilter)
                .err()
                .map(|e| format!("{:?}", &e.kind())),
            Some(format!("{:?}", io::ErrorKind::Other))
        );
    }

    #[test]
    fn test_read_propagates_error() {
        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(FakeSource::new(&[]))),
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(
            reader
                .read(&InternalEventFilter)
                .err()
                .map(|e| format!("{:?}", &e.kind())),
            Some(format!("{:?}", io::ErrorKind::Other))
        );
    }

    #[test]
    fn test_poll_continues_after_error() {
        const EVENT: InternalEvent = InternalEvent::Event(Event::Resize(10, 10));

        let source = FakeSource::new(&[EVENT, EVENT]);

        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(source)),
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
        assert!(reader.read(&InternalEventFilter).is_err());
        assert!(reader
            .poll(Some(Duration::from_secs(0)), &InternalEventFilter)
            .unwrap());
    }

    #[test]
    fn test_read_continues_after_error() {
        const EVENT: InternalEvent = InternalEvent::Event(Event::Resize(10, 10));

        let source = FakeSource::new(&[EVENT, EVENT]);

        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(source)),
            skipped_events: Vec::with_capacity(32),
        };

        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
        assert!(reader.read(&InternalEventFilter).is_err());
        assert_eq!(reader.read(&InternalEventFilter).unwrap(), EVENT);
    }

    #[cfg(unix)]
    #[test]
    fn color_query_preserves_keys_and_discards_late_replies() {
        use crate::event::{filter::EventFilter, KeyCode};
        let a = InternalEvent::Event(Event::Key(KeyCode::Char('a').into()));
        let b = InternalEvent::Event(Event::Key(KeyCode::Char('b').into()));
        let mut events = vec![a.clone()];
        events.push(InternalEvent::KittyGraphics(true));
        events.push(InternalEvent::TerminalColor(10, None, (1, 2, 3)));
        events.push(b.clone());
        events.push(InternalEvent::TerminalColor(11, None, (4, 5, 6)));
        for slot in 0..16 {
            events.push(InternalEvent::TerminalColor(4, Some(slot), (7, 8, 9)));
        }
        events.push(InternalEvent::KittyGraphics(false));
        events.push(InternalEvent::TerminalColor(4, Some(15), (10, 11, 12)));
        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(FakeSource::with_events(&events))),
            skipped_events: Vec::new(),
        };
        let colors = reader
            .query_colors(Duration::from_secs(1), Duration::from_secs(1), true, || {
                Ok(())
            })
            .unwrap();
        assert!(colors.1);
        assert_eq!(colors.0.len(), 18);
        assert_eq!(reader.read(&EventFilter).unwrap(), a);
        assert_eq!(reader.read(&EventFilter).unwrap(), b);
        assert!(!reader.poll(Some(Duration::ZERO), &EventFilter).unwrap());
        assert!(reader.events.is_empty());
        assert!(reader.skipped_events.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn missing_reader_does_not_send_color_queries() {
        let mut reader = InternalEventReader {
            events: VecDeque::new(),
            source: None,
            skipped_events: Vec::new(),
        };
        assert!(reader
            .query_colors(Duration::ZERO, Duration::ZERO, false, || panic!(
                "must not send"
            ))
            .is_err());
    }

    #[cfg(unix)]
    fn unix_reader() -> (InternalEventReader, std::os::unix::net::UnixStream) {
        use crate::event::source::unix::UnixInternalEventSource;
        use crate::terminal::sys::file_descriptor::FileDesc;
        let (input, terminal) = std::os::unix::net::UnixStream::pair().unwrap();
        input.set_nonblocking(true).unwrap();
        #[cfg(not(feature = "libc"))]
        let fd = FileDesc::Owned(input.into());
        #[cfg(feature = "libc")]
        let fd = {
            use std::os::fd::IntoRawFd;
            FileDesc::new(input.into_raw_fd(), true)
        };
        let reader = InternalEventReader {
            events: VecDeque::new(),
            source: Some(Box::new(
                UnixInternalEventSource::from_file_descriptor(fd).unwrap(),
            )),
            skipped_events: Vec::new(),
        };
        (reader, terminal)
    }

    #[cfg(unix)]
    #[test]
    fn silent_probe_collects_replies_during_normal_key_reads() {
        use crate::event::{filter::EventFilter, KeyCode};
        use std::io::Write;
        let (mut reader, mut terminal) = unix_reader();
        let (_, _, pending) = reader
            .query_colors(
                Duration::from_secs(2),
                Duration::from_millis(10),
                true,
                || terminal.write_all(b"a"),
            )
            .unwrap();
        let pending = pending.expect("ordinary keys do not extend the probe");
        terminal
            .write_all(b"\x1b]11;#000000\x07\x1b]11;#ffffff\x07\x1b_Gi=53101;OK\x1b\\b")
            .unwrap();
        for c in ['a', 'b'] {
            assert!(reader
                .poll(Some(Duration::from_secs(1)), &EventFilter)
                .unwrap());
            assert_eq!(
                reader.read(&EventFilter).unwrap(),
                InternalEvent::Event(Event::Key(KeyCode::Char(c).into()))
            );
        }
        assert_eq!(pending.finish(), (vec![(11, None, (255, 255, 255))], true));
        assert!(!reader.poll(Some(Duration::ZERO), &EventFilter).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn expired_probe_consumes_replies_without_changing_capabilities() {
        use crate::event::{filter::EventFilter, KeyCode};
        use std::io::Write;
        let (mut reader, mut terminal) = unix_reader();
        let pending = reader
            .query_colors(Duration::from_secs(2), Duration::ZERO, true, || Ok(()))
            .unwrap()
            .2
            .unwrap();
        // Expire the collector before the UI has taken its snapshot.
        let parser = reader.source.as_mut().unwrap().parser().unwrap();
        parser.late.as_mut().unwrap().0 = std::time::Instant::now();
        terminal
            .write_all(b"\x1b]11;#ffffff\x07\x1b_Gi=53101;OK\x1b\\x")
            .unwrap();
        assert!(reader
            .poll(Some(Duration::from_secs(1)), &EventFilter)
            .unwrap());
        assert_eq!(
            reader.read(&EventFilter).unwrap(),
            InternalEvent::Event(Event::Key(KeyCode::Char('x').into()))
        );
        assert_eq!(pending.finish(), (Vec::new(), false));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_query_detaches_the_previous_collector() {
        let (mut reader, _terminal) = unix_reader();
        let pending = reader
            .query_colors(Duration::from_secs(2), Duration::ZERO, true, || Ok(()))
            .unwrap()
            .2
            .unwrap();
        let result = reader.query_colors(Duration::from_secs(2), Duration::ZERO, true, || {
            Err(io::ErrorKind::BrokenPipe.into())
        });
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::BrokenPipe);
        assert!(reader
            .source
            .as_mut()
            .unwrap()
            .parser()
            .unwrap()
            .late
            .is_none());
        assert_eq!(pending.finish(), (Vec::new(), false));
    }

    #[cfg(unix)]
    #[test]
    fn a_partial_string_keeps_the_full_probe_budget() {
        use std::io::Write;
        for prefix in [b"\x1b]11;rgb:".as_slice(), b"\x1b_Gi=53101;".as_slice()] {
            let (mut reader, mut terminal) = unix_reader();
            let (_, _, pending) = reader
                .query_colors(
                    Duration::from_millis(60),
                    Duration::from_millis(15),
                    true,
                    || terminal.write_all(prefix),
                )
                .unwrap();
            assert!(pending.is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_source_keeps_partial_and_late_colors_out_of_input() {
        use crate::event::{filter::EventFilter, KeyCode};
        use std::io::Write;
        for prefix in [b"".as_slice(), b"\x1b]4;15;rgb:".as_slice()] {
            let (mut reader, mut terminal) = unix_reader();
            let colors = reader
                .query_colors(
                    Duration::from_millis(40),
                    Duration::from_millis(40),
                    true,
                    || {
                        terminal.write_all(b"a")?;
                        terminal.write_all(prefix)
                    },
                )
                .unwrap();
            assert!(colors.0.is_empty() && !colors.1);
            // Query has actually timed out; the next write is a late response,
            // or the suffix of the response begun before that timeout.
            if prefix.is_empty() {
                terminal.write_all(b"\x1b]4;15;rgb:").unwrap();
            }
            terminal
                .write_all(b"a5a5/a5a5/a5a5\x1b\\\x1b_Gi=53101;OK\x1b\\b")
                .unwrap();
            for c in ['a', 'b'] {
                assert!(reader
                    .poll(Some(Duration::from_millis(200)), &EventFilter)
                    .unwrap());
                assert_eq!(
                    reader.read(&EventFilter).unwrap(),
                    InternalEvent::Event(Event::Key(KeyCode::Char(c).into()))
                );
            }
            assert!(!reader.poll(Some(Duration::ZERO), &EventFilter).unwrap());
            assert!(reader.events.is_empty());
            assert!(reader.skipped_events.is_empty());
        }
    }

    #[derive(Default)]
    struct FakeSource {
        events: VecDeque<InternalEvent>,
        error: Option<io::Error>,
    }

    impl FakeSource {
        fn new(events: &[InternalEvent]) -> FakeSource {
            FakeSource {
                events: events.to_vec().into(),
                error: Some(io::Error::new(io::ErrorKind::Other, "")),
            }
        }

        fn with_events(events: &[InternalEvent]) -> FakeSource {
            FakeSource {
                events: events.to_vec().into(),
                error: None,
            }
        }
    }

    impl EventSource for FakeSource {
        fn try_read(&mut self, _timeout: Option<Duration>) -> io::Result<Option<InternalEvent>> {
            // Return error if set in case there's just one remaining event
            if self.events.len() == 1 {
                if let Some(error) = self.error.take() {
                    return Err(error);
                }
            }

            // Return all events from the queue
            if let Some(event) = self.events.pop_front() {
                return Ok(Some(event));
            }

            // Return error if there're no more events
            if let Some(error) = self.error.take() {
                return Err(error);
            }

            // Timeout
            Ok(None)
        }

        #[cfg(feature = "event-stream")]
        fn waker(&self) -> super::super::sys::Waker {
            unimplemented!();
        }
    }
}
