//! What the terminal is told this program is doing (OSC 7501, the Program
//! Status Protocol, revision 0.4).
//!
//! A terminal that hosts several programs lists them by what they reported, and
//! one that reported nothing is a plain terminal to it. The window title's light
//! ([`crate::text::Light`]) says much the same to a person; this says it to the
//! program around us, and differs where the protocol does: `done` is work that
//! has just finished here, which an idle light does not tell apart from a
//! session that was only opened.
//!
//! **Sent without asking first.** The protocol has a query, but allows reports
//! without it, and a terminal has to ignore an OSC it does not know. The answer
//! to a query would arrive among the keys, and on Windows nothing reads it there
//! but the composer.

use atomcode_kernel::event::StopReason;

use crate::herdr::Report;
use crate::i18n::{t, Msg};

/// The name reported, and the command it is started with.
pub(crate) const APP: &str = "atomcode";

/// Takes back everything reported, on the way out.
pub(crate) const CLEAR: &str = "\x1b]7501;state=clear\x07";

/// What a blocked program waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Permission,
    Question,
    /// A password.
    Auth,
}

impl Need {
    /// Only the kind of wait: whoever is told may put it in a sidebar or a
    /// desktop notification, where a command line, a path or a question's words
    /// have no business.
    pub(crate) fn said(self) -> Msg<'static> {
        match self {
            Self::Permission => Msg::StatusNeedsApproval,
            Self::Question => Msg::StatusNeedsAnswer,
            Self::Auth => Msg::StatusNeedsPassword,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramStatus {
    Idle,
    Working,
    Blocked(Need),
    /// Finished, and not yet looked at.
    Done,
    Error,
}

impl ProgramStatus {
    /// The report.
    pub fn sequence(self) -> String {
        let blocked = |kind: &str, need: Need| {
            let msg = crate::ansi::base64(t(need.said()).as_bytes());
            format!("blocked:kind={kind}:msg={msg}")
        };
        let state = match self {
            Self::Idle => "idle".to_string(),
            Self::Working => "working".to_string(),
            Self::Blocked(need @ Need::Permission) => blocked("permission", need),
            Self::Blocked(need @ Need::Question) => blocked("question", need),
            Self::Blocked(need @ Need::Auth) => blocked("auth", need),
            Self::Done => "done".to_string(),
            Self::Error => "error".to_string(),
        };
        format!("\x1b]7501;state={state}:app={APP}\x07")
    }
}

/// What the screen knows this instant.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Now {
    pub waiting: Option<Need>,
    /// The lead is running, or a goal of its has more to do.
    pub working: bool,
    /// The work is not one of the lead's turns: a compaction, or a prompt
    /// whose turn has not begun.
    pub between_turns: bool,
    /// Messages wait to run after this turn, so its end is not the end.
    pub queued: bool,
    pub goal_paused: bool,
    /// A turn of the lead's is on record, so there is a session to resume.
    pub on_record: bool,
}

/// Follows the lead conversation, whichever one is on screen.
///
/// How a turn ended comes from the connection's own turn events and not from the
/// log on screen: those are the lead's alone, and a replay has none, so opening
/// yesterday's session does not announce that it is done.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    lead: String,
    /// A turn began and its end has not come. The agent says it is idle a moment
    /// before the turn's end arrives, and a rest reported in between would be
    /// taken for the outcome.
    open: bool,
    ended: Option<StopReason>,
    sent: Option<ProgramStatus>,
    /// Stays set while a member is on screen, whose turns say nothing about it.
    on_record: bool,
    sent_agent: Option<Report>,
}

impl Tracker {
    pub fn turn_started(&mut self) {
        self.open = true;
        self.ended = None;
    }

    pub fn turn_ended(&mut self, reason: StopReason) {
        self.open = false;
        self.ended = Some(reason);
    }

    /// The terminal dropped what it was told; say it again.
    pub fn forget_sent(&mut self) {
        self.sent = None;
        self.sent_agent = None;
    }

    /// The status to report, when it is not the one reported last.
    pub fn update(&mut self, lead: &str, now: Now) -> Option<ProgramStatus> {
        if self.lead != lead {
            self.lead = lead.to_string();
            self.open = false;
            self.ended = None;
            self.on_record = false;
        }
        self.on_record |= now.on_record || self.open;
        // Something newer than the last turn: its end is old news, not to be
        // announced a second time when this is over.
        if now.working && now.between_turns {
            self.ended = None;
        }
        let status = match (now.waiting, self.ended) {
            (Some(need), _) => ProgramStatus::Blocked(need),
            _ if now.working || self.open => ProgramStatus::Working,
            (_, Some(StopReason::Stopped)) if now.queued => ProgramStatus::Working,
            // A stop the person asked for is not a result to come and look at.
            (_, None | Some(StopReason::Cancelled)) => ProgramStatus::Idle,
            (_, Some(StopReason::Stopped)) if !now.goal_paused => ProgramStatus::Done,
            _ => ProgramStatus::Error,
        };
        (self.sent.replace(status) != Some(status)).then_some(status)
    }

    /// The same for whoever also keeps the session: due when the status is
    /// new, and when only the session is.
    pub fn update_agent(&mut self) -> Option<Report> {
        let report = Report {
            status: self.sent?,
            session: (self.on_record && !self.lead.is_empty()).then(|| self.lead.clone()),
        };
        (self.sent_agent.as_ref() != Some(&report)).then(|| {
            self.sent_agent = Some(report.clone());
            report
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKING: Now = Now {
        waiting: None,
        working: true,
        between_turns: false,
        queued: false,
        goal_paused: false,
        on_record: false,
    };

    fn rest() -> Now {
        Now::default()
    }

    #[test]
    fn a_report_is_the_protocols_own_grammar() {
        assert_eq!(
            ProgramStatus::Done.sequence(),
            "\x1b]7501;state=done:app=atomcode\x07"
        );
        for status in [
            ProgramStatus::Idle,
            ProgramStatus::Working,
            ProgramStatus::Error,
            ProgramStatus::Blocked(Need::Permission),
            ProgramStatus::Blocked(Need::Question),
            ProgramStatus::Blocked(Need::Auth),
        ] {
            let seq = status.sequence();
            let body = seq
                .strip_prefix("\x1b]7501;")
                .and_then(|s| s.strip_suffix('\x07'))
                .unwrap();
            for pair in body.split(':') {
                let (key, value) = pair.split_once('=').unwrap();
                assert!(key.bytes().all(|b| b.is_ascii_lowercase()), "{pair}");
                assert!(
                    value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b)),
                    "{pair}"
                );
            }
        }
        assert!(ProgramStatus::Blocked(Need::Auth)
            .sequence()
            .contains("state=blocked:kind=auth:msg="));
    }

    #[test]
    fn a_turn_ends_as_what_it_was() {
        for (reason, status) in [
            (StopReason::Stopped, ProgramStatus::Done),
            (StopReason::Cancelled, ProgramStatus::Idle),
            (StopReason::ProviderError, ProgramStatus::Error),
            (StopReason::Timeout, ProgramStatus::Error),
        ] {
            let mut t = Tracker::default();
            assert_eq!(t.update("s", rest()), Some(ProgramStatus::Idle));
            t.turn_started();
            assert_eq!(t.update("s", WORKING), Some(ProgramStatus::Working));
            assert_eq!(t.update("s", WORKING), None, "said once");
            t.turn_ended(reason);
            assert_eq!(t.update("s", rest()), Some(status), "{reason:?}");
            assert_eq!(t.update("s", rest()), None);
        }
    }

    #[test]
    fn an_idle_agent_whose_turn_has_not_ended_is_still_working() {
        let mut t = Tracker::default();
        t.update("s", rest());
        t.turn_started();
        assert_eq!(t.update("s", WORKING), Some(ProgramStatus::Working));
        assert_eq!(t.update("s", rest()), None);
        t.turn_ended(StopReason::Stopped);
        assert_eq!(t.update("s", rest()), Some(ProgramStatus::Done));
    }

    #[test]
    fn a_question_comes_before_the_turn_it_holds_up() {
        let mut t = Tracker::default();
        t.turn_started();
        t.update("s", WORKING);
        let asked = Now {
            waiting: Some(Need::Permission),
            ..WORKING
        };
        assert_eq!(
            t.update("s", asked),
            Some(ProgramStatus::Blocked(Need::Permission))
        );
        assert_eq!(t.update("s", WORKING), Some(ProgramStatus::Working));
    }

    #[test]
    fn a_result_is_announced_once() {
        let mut t = Tracker::default();
        t.turn_ended(StopReason::Stopped);
        t.update("", rest());
        assert_eq!(t.update("", rest()), None);
        // Compacting afterwards is not that turn finishing again.
        let compacting = Now {
            between_turns: true,
            ..WORKING
        };
        assert_eq!(t.update("", compacting), Some(ProgramStatus::Working));
        assert_eq!(t.update("", rest()), Some(ProgramStatus::Idle));
    }

    #[test]
    fn a_turn_with_more_queued_behind_it_is_not_done() {
        let mut t = Tracker::default();
        t.update("s", WORKING);
        t.turn_ended(StopReason::Stopped);
        let queued = Now {
            queued: true,
            ..rest()
        };
        assert_eq!(t.update("s", queued), None, "still working");
        assert_eq!(t.update("s", rest()), Some(ProgramStatus::Done));
    }

    #[test]
    fn another_session_starts_idle() {
        let mut t = Tracker::default();
        t.update("one", WORKING);
        t.turn_ended(StopReason::Stopped);
        assert_eq!(t.update("one", rest()), Some(ProgramStatus::Done));
        assert_eq!(t.update("two", rest()), Some(ProgramStatus::Idle));
    }

    #[test]
    fn a_goal_that_paused_itself_wants_a_look() {
        let mut t = Tracker::default();
        let paused = Now {
            goal_paused: true,
            ..rest()
        };
        assert_eq!(
            t.update("s", paused),
            Some(ProgramStatus::Idle),
            "opened so"
        );
        t.turn_ended(StopReason::Stopped);
        assert_eq!(t.update("s", paused), Some(ProgramStatus::Error));
        t.turn_ended(StopReason::Cancelled);
        assert_eq!(t.update("s", paused), Some(ProgramStatus::Idle));
    }

    #[test]
    fn a_session_can_be_resumed_once_a_turn_is_on_record() {
        let mut t = Tracker::default();
        let report = |status, session: Option<&str>| {
            Some(Report {
                status,
                session: session.map(String::from),
            })
        };
        t.update("one", rest());
        assert_eq!(t.update_agent(), report(ProgramStatus::Idle, None));
        assert_eq!(t.update_agent(), None, "said once");
        t.turn_started();
        t.update("one", WORKING);
        assert_eq!(
            t.update_agent(),
            report(ProgramStatus::Working, Some("one"))
        );
        t.turn_ended(StopReason::Cancelled);
        t.update("one", rest());
        assert_eq!(t.update_agent(), report(ProgramStatus::Idle, Some("one")));
        // Another session at rest: nothing new for the terminal, all of it here.
        let recorded = Now {
            on_record: true,
            ..rest()
        };
        assert_eq!(t.update("two", recorded), None);
        assert_eq!(t.update_agent(), report(ProgramStatus::Idle, Some("two")));
        // A new one has nothing to come back to yet.
        t.update("three", rest());
        assert_eq!(t.update_agent(), report(ProgramStatus::Idle, None));
    }

    #[test]
    fn what_the_terminal_dropped_is_said_again() {
        let mut t = Tracker::default();
        t.update("s", rest());
        t.forget_sent();
        assert_eq!(t.update("s", rest()), Some(ProgramStatus::Idle));
    }
}
