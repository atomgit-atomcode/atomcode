use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeZone, Utc, Weekday};

use super::SubagentError;

/// Recognize CLI diagnostics, never a successful agent's task response.
pub(super) fn permission_denied(diagnostic: &str) -> Option<SubagentError> {
    diagnostic.lines().map(str::trim).find_map(|line| {
        let message = line.strip_prefix("Error: ").unwrap_or(line);
        ["Permission denied", "Operation not permitted"]
            .iter()
            .any(|prefix| {
                message == *prefix
                    || message
                        .strip_prefix(prefix)
                        .is_some_and(|suffix| suffix.starts_with(" (os error "))
            })
            .then(|| SubagentError::PermissionDenied(message.to_owned()))
    })
}

pub(super) fn claude_quota(diagnostic: &str, now: DateTime<Utc>) -> Option<SubagentError> {
    let (message, reset) = diagnostic.lines().map(str::trim).find_map(|line| {
        let message = line.strip_prefix("Error: ").unwrap_or(line);
        let (kind, suffix) = message
            .strip_prefix("You've hit your ")?
            .split_once(" limit")?;
        if !claude_limit_kind(kind) {
            return None;
        }
        let reset = match suffix {
            "" => None,
            suffix if suffix.starts_with(" · resets ") => suffix.strip_prefix(" · resets "),
            suffix => {
                let (kind, reset) = suffix
                    .strip_prefix(" · your ")?
                    .split_once(" limit resets ")?;
                if !claude_limit_kind(kind) {
                    return None;
                }
                Some(reset)
            }
        };
        Some((message, reset))
    })?;
    Some(SubagentError::RateLimited {
        message: message.to_owned(),
        retry_at: reset.and_then(|reset| parse_claude_reset(reset, now)),
    })
}

/// The model family a quota message is about; `None` for a limit on every model.
pub(super) fn claude_limited_family(message: &str) -> Option<&'static str> {
    let kind = message
        .strip_prefix("You've hit your ")?
        .split_once(" limit")?
        .0;
    ["Opus", "Sonnet"]
        .into_iter()
        .find(|family| *family == kind)
}

fn claude_limit_kind(kind: &str) -> bool {
    matches!(
        kind,
        "session" | "5-hour" | "weekly" | "Opus" | "Sonnet" | "spend" | "spending"
    )
}

fn parse_claude_reset(reset: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if let Ok(timestamp) = DateTime::parse_from_rfc3339(reset) {
        return Some(timestamp.to_utc());
    }
    if let Some((time, zone)) = reset.strip_suffix(')').and_then(|s| s.rsplit_once(" (")) {
        next_claude_reset(time, now, zone.parse::<chrono_tz::Tz>().ok()?)
    } else {
        next_claude_reset(reset, now, Local)
    }
}

fn next_claude_reset(
    reset: &str,
    now: DateTime<Utc>,
    zone: impl TimeZone,
) -> Option<DateTime<Utc>> {
    let (weekday, clock) = reset
        .split_once(' ')
        .and_then(|(day, clock)| Some((Some(day.parse::<Weekday>().ok()?), clock)))
        .unwrap_or((None, reset));
    let time = NaiveTime::parse_from_str(clock, "%I:%M%p")
        .ok()
        .or_else(|| {
            let (hour, meridiem) = clock.split_at_checked(clock.len().checked_sub(2)?)?;
            NaiveTime::parse_from_str(&format!("{hour}:00{meridiem}"), "%I:%M%p").ok()
        })?;
    let today = now.with_timezone(&zone).date_naive();
    let days_ahead = if weekday.is_some() { 7 } else { 1 };
    (0..=days_ahead).find_map(|offset| {
        let date = today.checked_add_days(Days::new(offset))?;
        if weekday.is_some_and(|day| date.weekday() != day) {
            return None;
        }
        let deadline = date
            .and_time(time)
            .and_local_timezone(zone.clone())
            .latest()?
            .to_utc();
        (deadline > now).then_some(deadline)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_quota_recognizes_current_limit_diagnostics() {
        let now = "2026-11-18T15:58:00Z".parse().unwrap();
        for kind in ["session", "5-hour", "weekly", "Opus", "Sonnet"] {
            let diagnostic =
                format!("Error: You've hit your {kind} limit · resets 1AM (Asia/Shanghai)");
            assert!(matches!(
                claude_quota(&diagnostic, now),
                Some(SubagentError::RateLimited { retry_at: Some(at), .. })
                    if at.to_rfc3339() == "2026-11-18T17:00:00+00:00"
            ));
        }
        assert!(matches!(
            claude_quota(
                "You've hit your spend limit · your session limit resets 1am (Asia/Shanghai)",
                now
            ),
            Some(SubagentError::RateLimited {
                retry_at: Some(_),
                ..
            })
        ));
        assert_eq!(
            claude_limited_family("You've hit your Opus limit · resets 1am"),
            Some("Opus")
        );
        for all_models in [
            "You've hit your weekly limit · resets 1am",
            "You've hit your spend limit · your Opus limit resets 1am",
        ] {
            assert_eq!(claude_limited_family(all_models), None, "{all_models}");
        }
        assert!(claude_quota("You've hit your context limit", now).is_none());
        assert!(claude_quota("You've hit your weekly limit in this example", now).is_none());
    }

    #[test]
    fn claude_reset_supports_local_times_and_weekdays() {
        let now: DateTime<Utc> = "2026-11-18T15:58:00Z".parse().unwrap();
        let tomorrow = now.with_timezone(&Local).date_naive().succ_opt().unwrap();
        let local_time = tomorrow.and_hms_opt(15, 45, 0).unwrap();
        let after_today_reset = tomorrow.pred_opt().unwrap().and_hms_opt(16, 0, 0).unwrap();
        let after_today_reset = Local
            .from_local_datetime(&after_today_reset)
            .latest()
            .unwrap()
            .to_utc();
        assert_eq!(
            parse_claude_reset("3:45pm", after_today_reset),
            Local
                .from_local_datetime(&local_time)
                .latest()
                .map(|time| time.to_utc())
        );
        assert_eq!(
            parse_claude_reset("Mon 12:00am (Asia/Shanghai)", now)
                .unwrap()
                .to_rfc3339(),
            "2026-11-22T16:00:00+00:00"
        );
    }

    #[test]
    fn claude_quota_resolves_the_next_local_reset_across_midnight() {
        let now = "2026-11-18T15:58:00Z".parse().unwrap();
        let error = claude_quota(
            "You've hit your session limit · resets 1:20am (Asia/Shanghai)",
            now,
        );
        assert!(matches!(
            error,
            Some(SubagentError::RateLimited { retry_at: Some(at), .. })
                if at.to_rfc3339() == "2026-11-18T17:20:00+00:00"
        ));
        assert!(matches!(
            claude_quota("You've hit your session limit · resets later", now),
            Some(SubagentError::RateLimited { retry_at: None, .. })
        ));
        assert_eq!(
            parse_claude_reset("1am (Asia/Shanghai)", now)
                .unwrap()
                .to_rfc3339(),
            "2026-11-18T17:00:00+00:00"
        );
    }
}
