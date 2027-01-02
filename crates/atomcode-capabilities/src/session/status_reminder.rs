//! The current date, told to the model as a note in the conversation, so it can resolve
//! relative dates ("yesterday") into concrete `after`/`before` for [`recall`](super::recall).
//! Deliberately DATE-only: wall-clock time, context pressure, and round counters are runtime
//! concerns and are not pushed to the model.
//!
//! This is the SOLE current-date source, and WHERE it sits decides what every request costs.
//! An endpoint caches the request it was sent *and the answer it wrote after it*, and charges
//! full price from the first byte that differs:
//!
//! * In the system prompt a new day re-prefills the whole conversation.
//! * At the end of each request, taken off again for the next one, the note stood between the
//!   request and the answer: the answer was never where the cache had it, so every round paid
//!   for the previous answer again.
//!
//! So the note goes into the log once, where it first applies, and stays there. A later day, or
//! a compaction that folded the note away, adds a new one; nothing already sent moves.
//!
//! The body is wrapped in `<system-reminder>…</system-reminder>` so the model reads it as
//! INJECTED CONTEXT, not the user's own words. Wall-clock lives in L1 (the kernel is
//! clock-free); the caller passes the system-local time in.

use chrono::{DateTime, Local};

const OPENING: &str = "Current date: ";

/// The note for `now`.
///
/// Date + weekday only — NO wall-clock time. The minute-level clock made chatty weak models
/// (e.g. deepseek-v4-flash) editorialize about the hour ("要休息了吗？快 1 点了") instead of
/// working, and relative-date resolution for `recall` needs only the date.
fn date_note(now: DateTime<Local>) -> String {
    crate::reminder::system_reminder(&format!("{OPENING}{}", now.format("%Y-%m-%d (%a)")))
}

/// Whether `text` is a date note, of any day.
pub fn is_date_note(text: &str) -> bool {
    crate::reminder::is_system_reminder(text)
        && text
            .strip_prefix(&format!("<{}>\n", crate::reminder::SYSTEM_REMINDER_TAG))
            .is_some_and(|body| body.starts_with(OPENING))
}

/// The note to add before the next request, or `None` while the last one in `said` — what the
/// model will be shown, in order — is still right.
pub fn date_note_due<'a>(
    mut said: impl DoubleEndedIterator<Item = &'a str>,
    now: DateTime<Local>,
) -> Option<String> {
    let note = date_note(now);
    let last = said.rfind(|text| is_date_note(text));
    (last != Some(note.as_str())).then_some(note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 6, day, hour, minute, 0)
            .single()
            .unwrap()
    }

    #[test]
    fn the_note_is_the_wrapped_date_and_nothing_else() {
        // No clock (weak models editorialize about the hour) and no context gauge or round
        // counter (weak models turn those into artificial urgency).
        assert_eq!(
            date_note(at(15, 17, 34)),
            "<system-reminder>\nCurrent date: 2026-06-15 (Mon)\n</system-reminder>"
        );
    }

    #[test]
    fn a_day_is_told_once_and_the_next_day_again() {
        let monday = date_note_due(["hi"].into_iter(), at(15, 9, 0)).expect("nothing said yet");
        let said = ["hi", monday.as_str(), "an answer"];
        assert_eq!(date_note_due(said.into_iter(), at(15, 23, 59)), None);
        let tuesday = date_note_due(said.into_iter(), at(16, 0, 0)).expect("a new day");
        assert!(tuesday.contains("2026-06-16 (Tue)"), "{tuesday}");
        // The latest note is the one that counts: Monday's is still in the history.
        let said = [monday.as_str(), "an answer", tuesday.as_str(), "another"];
        assert_eq!(date_note_due(said.into_iter(), at(16, 8, 0)), None);
    }

    #[test]
    fn a_compaction_that_folded_the_note_away_brings_it_back() {
        assert!(date_note_due(["summary of the work so far"].into_iter(), at(15, 9, 0)).is_some());
    }

    #[test]
    fn a_date_the_person_wrote_is_not_the_note() {
        assert!(
            date_note_due(["Current date: 2026-06-15 (Mon)"].into_iter(), at(15, 9, 0)).is_some()
        );
    }
}
