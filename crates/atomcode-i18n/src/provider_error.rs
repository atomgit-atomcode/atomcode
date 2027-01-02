//! What a failed model request is called when it is told to a person.
//!
//! The provider layer reports a failure as one diagnostic string: sometimes a
//! sentence out of [`crate::product`] that already says what happened and what
//! to do, sometimes a status and the service's own words, sometimes a chain of
//! transport errors. The string itself is kept unchanged for the log and for
//! `/errors`; this turns it into the sentence that is shown.
//!
//! Every front end reads the same one, so the same failure is not explained in
//! the terminal and raw in the browser.

use crate::product::{self, Msg as Said};
use crate::runtime::current_locale;
use crate::screen::{t, Msg};
use crate::Locale;
use std::sync::OnceLock;

const LOCALES: [Locale; 2] = [Locale::En, Locale::ZhCn];

/// Stand-ins for the filled-in values of a table entry. What is left between
/// them is what the entry always says.
const MARK: &str = "\u{1}";
const MARK_CODE: u16 = 64_321;
const MARK_COUNT: usize = 987_654_321;
const MARK_TIMES: u32 = 987_654_321;

/// The longest a shown sentence gets, in characters. The whole diagnostic is
/// one click away.
const SHOWN_CHARS: usize = 420;
/// The longest quotation of a service's own words, in characters.
const QUOTED_CHARS: usize = 160;

/// How much of the original error [`advice_with_original`] shows.
const ORIGINAL_CHARS: usize = 600;

/// The diagnostic without the labels the transport puts in front of it.
fn bare(error: &str) -> &str {
    let mut rest = error.trim();
    loop {
        let next = ["provider error: ", "open failed: ", "stream read error: "]
            .iter()
            .find_map(|label| rest.strip_prefix(label));
        match next {
            Some(next) => rest = next.trim_start(),
            None => return rest,
        }
    }
}

/// The first stretch an entry always says that is long enough to be told from
/// other text by. A value can stand at the very start of an entry.
fn fixed_part(said: &str) -> Option<String> {
    let code = MARK_CODE.to_string();
    let count = MARK_COUNT.to_string();
    said.split(MARK)
        .flat_map(|part| part.split(code.as_str()))
        .flat_map(|part| part.split(count.as_str()))
        // An entry may end in a space for the details that follow, and a
        // diagnostic may have come without any.
        .map(str::trim)
        .find(|part| part.chars().count() >= 8)
        .map(str::to_owned)
}

/// Whether `error` holds what the product's table says for `msg`, in whichever
/// language it was written.
fn says(error: &str, msg: Said<'_>) -> bool {
    LOCALES.into_iter().any(|locale| {
        fixed_part(&product::t_with(locale, msg.clone())).is_some_and(|part| error.contains(&part))
    })
}

/// The entries that say what happened and what to do about it. Shown as they
/// are: a general sentence in their place would hide the only useful part.
fn explained_parts() -> &'static [String] {
    static PARTS: OnceLock<Vec<String>> = OnceLock::new();
    PARTS.get_or_init(|| {
        let entries = [
            Said::ChatEndpointNotFound {
                code: MARK_CODE,
                url: MARK,
                suggestion: None,
                detail: MARK,
            },
            Said::ChatModelUnavailable {
                code: MARK_CODE,
                detail: MARK,
            },
            Said::ChatUpstreamErrorBody {
                url: MARK,
                detail: MARK,
            },
            Said::ChatNotAnEventStream {
                url: MARK,
                content_type: MARK,
                head: MARK,
                suggestion: None,
            },
            Said::ProviderContentBlocked {
                output: Some(true),
                detail: MARK,
            },
            Said::ProviderContentBlocked {
                output: Some(false),
                detail: MARK,
            },
            Said::ProviderContentBlocked {
                output: None,
                detail: MARK,
            },
            Said::ProviderCodingPlanMissing,
            Said::ProviderBodyTooLarge {
                actual: MARK_COUNT,
                limit: MARK_COUNT,
            },
            Said::ProviderToolArgsTooLarge,
            Said::ProviderToolDeltasTooMany,
            Said::ProviderOutputFiltered,
            Said::ProviderFinishUnknown,
            Said::ProviderNeedsResponses { model: MARK },
            Said::ProviderEffortUnsupported,
            Said::ProviderProxyUnreachable { proxy: MARK },
            Said::ProviderConnectionDroppedAfter {
                attempts: MARK_TIMES,
            },
            Said::ProviderConnectionDropped,
            Said::ProviderStreamEndedEarly { missing: MARK },
            Said::StreamRecoveryExhausted {
                max_recoveries: MARK_TIMES,
            },
            Said::StreamRecoveryExhausted { max_recoveries: 0 },
            Said::StreamRecoveryUnsafeTools,
            Said::StreamRecoveryNoProgress,
            Said::ReasoningLoopStopped,
            Said::TeamMemberBudgetSpent,
        ];
        LOCALES
            .into_iter()
            .flat_map(|locale| {
                entries
                    .iter()
                    .filter_map(move |entry| fixed_part(&product::t_with(locale, entry.clone())))
            })
            .collect()
    })
}

/// The sentence of `error` that explains it, when the provider layer wrote one,
/// without the raw diagnostic that follows.
fn explained(error: &str) -> Option<String> {
    static DETAIL: OnceLock<Vec<String>> = OnceLock::new();
    let details = DETAIL.get_or_init(|| {
        LOCALES
            .into_iter()
            .map(|locale| {
                product::t_with(locale, Said::ProviderErrorDetail { detail: "" })
                    .trim()
                    .to_owned()
            })
            .collect()
    });
    error.lines().map(bare).find_map(|line| {
        if !explained_parts().iter().any(|part| line.contains(part)) {
            return None;
        }
        let end = details
            .iter()
            .filter_map(|label| line.find(label.as_str()))
            .min()
            .unwrap_or(line.len());
        Some(shortened(line.get(..end).unwrap_or(line), SHOWN_CHARS))
    })
}

/// `text` on one line, at most `most` characters of it.
fn shortened(text: &str, most: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= most {
        return flat;
    }
    let mut cut: String = flat.chars().take(most).collect();
    cut.push('…');
    cut
}

/// The service's own words, for a failure nothing here can name. `None` when
/// there are none a person could read: an empty body, a page, a raw object.
fn quoted(error: &str) -> Option<String> {
    let mut words = bare(error).lines().next()?.trim();
    if let Some(rest) = words.strip_prefix("HTTP ") {
        words = rest
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(':')
            .trim_start();
    }
    // The error type and code some services answer with, as our own label.
    if let Some((_, rest)) = words
        .strip_prefix('[')
        .and_then(|inside| inside.split_once("] "))
    {
        words = rest.trim_start();
    }
    let words = words.trim_end_matches(['.', '。', ' ']);
    let readable = !words.starts_with(['{', '<', '[']) && words.chars().any(char::is_alphabetic);
    readable.then(|| shortened(words, QUOTED_CHARS))
}

fn authentication_expired(error: &str) -> bool {
    // The provider's terminal auth error has no HTTP prefix. Match only its
    // known headline, including persisted errors from the other UI language.
    let error = bare(error);
    LOCALES
        .into_iter()
        .any(|locale| error == product::t_with(locale, Said::ChatAuthExpired))
}

/// The localized headline of a refreshed credential being refused, without the
/// server's own words (those stay in the expandable detail).
fn fresh_credential_rejected(error: &str) -> Option<String> {
    let error = bare(error);
    let headline = Said::ChatFreshAuthRejected { detail: "" };
    LOCALES
        .into_iter()
        .any(|locale| error.starts_with(product::t_with(locale, headline.clone()).trim_end()))
        .then(|| {
            let text = product::t(headline).into_owned();
            // Drop the trailing "The server said:" label along with its value.
            let end = text.trim_end().trim_end_matches([':', '：']);
            end.char_indices()
                .rev()
                .find(|(_, c)| matches!(c, '。' | '.'))
                .and_then(|(at, c)| end.get(..at + c.len_utf8()))
                .unwrap_or(end)
                .to_string()
        })
}

fn status(error: &str) -> Option<u16> {
    let error = bare(error);
    // The headlines the provider layer gives two statuses, code included.
    for (headline, code) in [
        (Said::ProviderApiKeyRejected, 401),
        (Said::ProviderBalanceEmpty, 402),
    ] {
        if LOCALES
            .into_iter()
            .any(|locale| error.starts_with(&*product::t_with(locale, headline.clone())))
        {
            return Some(code);
        }
    }
    // Read an explicit outer status, never digits in model names or stack traces.
    let code = error
        .strip_prefix("HTTP ")
        .or_else(|| error.strip_prefix('['))?;
    let digits = code.get(..3)?;
    if !matches!(code.as_bytes().get(3), Some(b']' | b':' | b' ')) {
        return None;
    }
    digits
        .parse::<u16>()
        .ok()
        .filter(|n| (400..600).contains(n))
}

fn system_proxy_refresh_failed(error: &str) -> bool {
    // Turn history stores the diagnostic text. Match the local transport's
    // headline so older sessions get the hint without changing their format.
    let detail = bare(error);
    detail.starts_with("could not refresh system proxy settings: ")
        || detail == "system proxy refresh timed out"
}

fn model_proxy_failed(error: &str) -> bool {
    let detail = bare(error);
    detail.starts_with("model proxy misconfigured: ")
        || LOCALES.into_iter().any(|locale| {
            // The part in front of the address is all that is sure to be there:
            // the diagnostic goes on with the transport's own words.
            product::t_with(
                locale,
                Said::ProviderModelProxyUnreachable { address: MARK },
            )
            .split(MARK)
            .next()
            .is_some_and(|lead| detail.contains(lead.trim_end()))
        })
}

/// The overflow ladder gave up. Its own words, kept as the diagnostic, say so;
/// every way it ends carries them, whatever the service answered before.
fn context_full(error: &str) -> bool {
    error.contains("Run /compact to summarize earlier turns")
}

/// Whether `text` is what [`advice`] says about a full context, in whichever
/// language it was drawn.
pub fn advises_context_full(text: &str) -> bool {
    LOCALES
        .into_iter()
        .any(|locale| text.starts_with(&*crate::screen::t_with(locale, Msg::ContextFull)))
}

/// Whether `error` closes a turn whose process ended before it did: written
/// when the session is next opened, in the language of that moment.
pub fn is_unfinished_run(error: &str) -> bool {
    says(error, Said::SessionStoppedUnfinished)
        || error.starts_with("Runtime exited before this turn finished")
}

/// Whether `detail` is the harness saying that it goes on by itself: continuing
/// a broken reply, or resending after a reasoning loop. In whichever language it
/// was written.
pub fn continues_by_itself(detail: &str) -> bool {
    // Sessions saved before the notice was translated hold the Chinese one.
    LOCALES.into_iter().any(|locale| {
        if detail == product::t_with(locale, Said::ReasoningLoopRetry) {
            return true;
        }
        product::t_with(
            locale,
            Said::StreamRecoveryRetry {
                attempt: 1,
                max_recoveries: 1,
                delay_secs: 1,
            },
        )
        .split('1')
        .next()
        .is_some_and(|lead| detail.starts_with(lead))
    })
}

/// The wait the service asked for and automatic retries would not sit out, as
/// `llm-retry` appends it.
fn asked_to_wait(error: &str) -> Option<u64> {
    let (_, wait) = error.trim_end().rsplit_once("(Retry-After: ")?;
    wait.strip_suffix("s)")?.parse().ok()
}

/// Whether the service was reached and sent no response headers in time.
fn headers_late(error: &str) -> bool {
    LOCALES.into_iter().any(|locale| {
        [
            Said::ProviderHeadersLate { waited: MARK },
            Said::ProviderHeadersBudgetSpent { waited: MARK },
        ]
        .into_iter()
        .any(|msg| {
            product::t_with(locale, msg)
                .split(MARK)
                .next()
                .is_some_and(|lead| error.contains(lead.trim_end()))
        })
    })
}

fn partial_reply_preserved(error: &str) -> bool {
    let error = bare(error);
    says(error, Said::ProviderReplyInterrupted)
        // i18n-exempt: what older sessions hold, classified not shown
        || error.starts_with("响应中断:为避免重复输出或工具执行,未自动重放;已保留可安全保存的部分回复。")
        // i18n-exempt: what older sessions hold, classified not shown
        || error.starts_with("响应中断：为避免重复输出或工具执行，未自动重放")
}

/// One kind of failure: what it is called, and what can be done about it.
struct Kind {
    reason: Msg<'static>,
    action: Msg<'static>,
    /// The name says too little by itself, so the service's words go with it.
    quote: bool,
}

fn kind(error: &str) -> Kind {
    let known = |reason, action| Kind {
        reason,
        action,
        quote: false,
    };
    let quoting = |reason, action| Kind {
        reason,
        action,
        quote: true,
    };
    let lower = error.to_ascii_lowercase();
    let any = |marks: &[&str]| marks.iter().any(|mark| lower.contains(mark));
    match status(error) {
        Some(401) => {
            return known(
                Msg::ProviderAuthenticationFailed,
                Msg::ProviderCheckCredentials,
            )
        }
        Some(402) => return known(Msg::ProviderOutOfCredit, Msg::ProviderTopUp),
        Some(403) => return known(Msg::ProviderAccessDenied, Msg::ProviderCheckAccess),
        Some(404) => {
            return quoting(Msg::ProviderNotFound, Msg::ProviderCheckModelAndAddress);
        }
        Some(413) => return known(Msg::ProviderRequestTooLarge, Msg::ProviderShrinkRequest),
        Some(429) => return known(Msg::ProviderRateLimitError, Msg::ProviderTryAgain),
        Some(500 | 502..=504) if any(&["overloaded"]) => {
            return known(Msg::ProviderBusy, Msg::ProviderTryAgain)
        }
        Some(500..=599) => return known(Msg::ProviderUnavailable, Msg::ProviderTryAgain),
        Some(_) => return quoting(Msg::ProviderRequestRefused, Msg::ProviderCheckRequest),
        None => {}
    }
    if partial_reply_preserved(error) {
        known(Msg::ProviderPartialReply, Msg::ProviderContinueReply)
    } else if system_proxy_refresh_failed(error) {
        known(
            Msg::ProviderSystemProxyReadFailed,
            Msg::ProviderCheckSystemProxy,
        )
    } else if model_proxy_failed(error) {
        known(Msg::ProviderModelProxyFailed, Msg::ProviderCheckModelProxy)
    } else if any(&["without sending tls close_notify"]) {
        known(Msg::ProviderTlsInterrupted, Msg::ProviderCheckConnection)
    } else if any(&["builder error", "relative url without a base"]) {
        known(Msg::ProviderAddressInvalid, Msg::ProviderFixAddress)
    } else if headers_late(error) || any(&["stream idle timeout"]) {
        known(Msg::ProviderResponseTimeout, Msg::ProviderTryAgain)
    // i18n-exempt: protocol marker, classified not shown
    } else if any(&["connection timed out"]) || error.contains("等待首字节超过") {
        known(Msg::ProviderConnectionTimeout, Msg::ProviderCheckConnection)
    } else if any(&["overloaded"]) {
        known(Msg::ProviderBusy, Msg::ProviderTryAgain)
    // i18n-exempt: how a Chinese Windows says it, classified not shown
    } else if any(&["certificate", "证书"]) {
        known(
            Msg::ProviderCertificateFailed,
            Msg::ProviderCheckCertificate,
        )
    } else if any(&[
        "connection refused",
        "connection reset",
        "dns error",
        "failed to lookup",
        "error sending request",
    ]) {
        known(Msg::ProviderConnectionError, Msg::ProviderCheckConnection)
    } else {
        quoting(Msg::ProviderUnknownError, Msg::ProviderCheckRequest)
    }
}

/// `sentences`, as one paragraph in the current language.
fn paragraph<'a>(sentences: impl IntoIterator<Item = &'a str>) -> String {
    let gap = match current_locale() {
        Locale::ZhCn => "",
        Locale::En => " ",
    };
    sentences.into_iter().collect::<Vec<_>>().join(gap)
}

/// `clause` closed off as a sentence in the current language.
fn sentence(clause: &str) -> String {
    let clause = clause.trim_end();
    if clause.ends_with(['。', '.', '…', '！', '!', '？', '?']) {
        return clause.to_owned();
    }
    match current_locale() {
        Locale::ZhCn => format!("{clause}。"),
        Locale::En => format!("{clause}."),
    }
}

/// What went wrong, in a few words: for a line that has more to say.
pub fn reason(error: &str) -> String {
    if context_full(error) {
        return t(Msg::ContextFull).into_owned();
    }
    if authentication_expired(error) {
        return product::t(Said::ChatAuthExpired).into_owned();
    }
    if let Some(headline) = fresh_credential_rejected(error) {
        return headline;
    }
    let reason = t(kind(error).reason).into_owned();
    match status(error) {
        Some(status) => t(Msg::ProviderErrorStatus {
            reason: &reason,
            status,
        })
        .into_owned(),
        None => reason,
    }
}

/// What went wrong and what to do about it: the whole of what is shown for a
/// request that failed for good.
pub fn advice(error: &str) -> String {
    if context_full(error) {
        return paragraph([&*t(Msg::ContextFull), &*t(Msg::ContextFullAdvice)]);
    }
    if authentication_expired(error) || fresh_credential_rejected(error).is_some() {
        return reason(error);
    }
    if let Some(said) = explained(error) {
        return said;
    }
    let kind = kind(error);
    let mut what = reason(error);
    if let Some(words) = kind.quote.then(|| quoted(error)).flatten() {
        what = t(Msg::ProviderReasonQuoted {
            reason: &what,
            words: &words,
        })
        .into_owned();
    }
    let mut said = vec![sentence(&what), t(kind.action).into_owned()];
    if error
        .to_ascii_lowercase()
        .contains("no fallback model group found")
    {
        said.push(t(Msg::ProviderNoFallback).into_owned());
    }
    if let Some(secs) = asked_to_wait(error) {
        said.push(t(Msg::ProviderRetryAfter { secs }).into_owned());
    }
    paragraph(said.iter().map(String::as_str))
}

/// [`advice`], then the original error on a line of its own: for a place that
/// has nowhere to unfold it.
pub fn advice_with_original(error: &str) -> String {
    let said = advice(error);
    let original = shortened(bare(error), ORIGINAL_CHARS);
    if original.is_empty() || said.contains(&original) {
        return said;
    }
    format!(
        "{said}\n{}",
        t(Msg::ProviderOriginalError { error: &original })
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session keeps what it was told in the language of that day; reading it
    /// later in the other language must not change what it means.
    #[test]
    fn a_saved_notice_is_understood_in_either_language() {
        let _guard = crate::test_lock();
        use crate::{
            product::{t_with, Msg as Said},
            Locale,
        };
        for locale in [Locale::En, Locale::ZhCn] {
            let late = t_with(locale, Said::ProviderHeadersLate { waited: "300s" });
            let error = format!("open failed: {late}");
            assert_eq!(reason(&error), t(Msg::ProviderResponseTimeout), "{error}");
            let cut = t_with(locale, Said::ProviderReplyInterrupted);
            assert_eq!(reason(&cut), t(Msg::ProviderPartialReply), "{cut}");
            for retry in [
                t_with(locale, Said::ReasoningLoopRetry),
                t_with(
                    locale,
                    Said::StreamRecoveryRetry {
                        attempt: 2,
                        max_recoveries: 3,
                        delay_secs: 4,
                    },
                ),
            ] {
                assert!(continues_by_itself(&retry), "{retry}");
            }
        }
        // The words of sessions older than the translation.
        assert!(continues_by_itself(
            "检测到推理复读，正在重新生成（1/1）..."
        ));
    }

    #[test]
    fn a_model_proxy_failure_names_the_setting_to_check() {
        let _guard = crate::test_lock();
        for error in [
            "open failed: 无法通过模型代理 http://h:1 连接模型服务。详情: error sending request",
            "provider error: model proxy misconfigured: the model proxy has no address",
        ] {
            assert_eq!(reason(error), t(Msg::ProviderModelProxyFailed));
            assert!(advice(error).contains("/config"));
        }
    }

    #[test]
    fn a_continuing_reply_is_not_summed_up_as_a_failure() {
        let _guard = crate::test_lock();
        use crate::product::{t_with, Locale, Msg as ProductMsg};
        for locale in [Locale::En, Locale::ZhCn] {
            let said = t_with(
                locale,
                ProductMsg::StreamRecoveryRetry {
                    attempt: 2,
                    max_recoveries: 3,
                    delay_secs: 4,
                },
            );
            assert!(continues_by_itself(&said), "{said}");
        }
        assert!(!continues_by_itself("HTTP 503: down"));
    }

    #[test]
    fn the_wait_a_service_asked_for_and_its_silence_are_said() {
        let _guard = crate::test_lock();
        let shown = advice("HTTP 503: busy (Retry-After: 90s)");
        assert!(shown.contains("90"), "{shown}");
        assert!(!advice("HTTP 503: busy").contains("90"));
        assert_eq!(
            reason("stream idle timeout (first_content): no content for 600000ms"),
            t(Msg::ProviderResponseTimeout)
        );
    }

    #[test]
    fn system_proxy_read_errors_have_a_specific_recovery_hint() {
        let _guard = crate::test_lock();
        for error in [
            "could not refresh system proxy settings: ProxyServer: settings are incomplete or changing (OS error 2).",
            "provider error: open failed: system proxy refresh timed out",
        ] {
            assert_eq!(reason(error), t(Msg::ProviderSystemProxyReadFailed));
            assert!(advice(error).contains("/proxy no_proxy"));
            assert!(!advice(error).contains("ProxyServer"));
        }
        assert!(
            !advice("HTTP 503: could not refresh system proxy settings: upstream")
                .contains("/proxy no_proxy")
        );
    }

    #[test]
    fn a_refused_fresh_login_is_not_reported_as_an_expired_one() {
        let _guard = crate::test_lock();
        use crate::product::{t_with, Locale, Msg as ProductMsg};
        for locale in [Locale::En, Locale::ZhCn] {
            let raw = t_with(
                locale,
                ProductMsg::ChatFreshAuthRejected {
                    detail: "token rejected",
                },
            );
            for error in [raw.to_string(), format!("provider error: {raw}")] {
                let shown = advice(&error);
                assert!(shown.contains("401") && shown.contains("/login"), "{shown}");
                assert!(!shown.contains("token rejected"), "{shown}");
                assert!(shown.ends_with(['.', '。']), "{shown}");
                assert!(!authentication_expired(&error));
            }
        }
    }

    #[test]
    fn a_full_context_is_not_blamed_on_the_service() {
        let _guard = crate::test_lock();
        // What the overflow ladder says when it gives up, before and after the
        // service refused the request itself.
        let ladder = "no further safe reduction is available; model=m, context_window=48000 tokens; Run /compact to summarize earlier turns, clear or start a new session, or switch to a model with a larger context window before retrying.";
        for error in [
            format!("provider error: The request still exceeds the usable context window after safe compaction ({ladder})."),
            format!("HTTP 400: maximum context length is 48000 tokens ({ladder})"),
        ] {
            let shown = advice(&error);
            assert!(shown.contains(&*t(Msg::ContextFullAdvice)), "{shown}");
            assert!(!shown.contains(&*t(Msg::ProviderCheckRequest)), "{shown}");
            assert!(advises_context_full(&shown));
        }
        assert!(!advises_context_full(&advice("HTTP 503: down")));
    }

    #[test]
    fn service_errors_have_actions_without_claiming_a_403_is_quota_exhaustion() {
        let _guard = crate::test_lock();
        let denied = "HTTP 403: [403] litellm.APIError: overloaded; No fallback model group found for original model_group=lumen-alpha";
        let text = advice(denied);
        assert!(text.contains(&*t(Msg::ProviderAccessDenied)));
        assert!(text.contains(&*t(Msg::ProviderCheckAccess)));
        assert!(text.contains(&*t(Msg::ProviderNoFallback)));
        assert!(!text.contains("lumen-alpha"));
        assert!(!text.contains(&*t(Msg::ProviderBusy)));
        let busy = advice("provider error: [500] litellm: Our servers are currently overloaded");
        assert!(busy.contains(&*t(Msg::ProviderBusy)));
        assert!(busy.contains(&*t(Msg::ProviderTryAgain)));
        assert!(advice("HTTP 503: unavailable").contains(&*t(Msg::ProviderUnavailable)));
        assert!(advice("HTTP 401: denied").contains(&*t(Msg::ProviderCheckCredentials)));
        assert_eq!(
            status("model-503 returned an unknown error with nested [403]"),
            None
        );
        assert_eq!(status("HTTP 5030: unknown"), None);
    }

    /// Every failure a person can put right is told as itself: what it is, and
    /// where to go. The general sentence is for what nothing here can name.
    #[test]
    fn a_failure_that_can_be_put_right_is_told_as_itself() {
        let _guard = crate::test_lock();
        for locale in LOCALES {
            crate::set_locale(locale);
            let general = t(Msg::ProviderUnknownError).into_owned();
            let http = |headline, code, detail| {
                product::t(Said::ProviderHttpHeadline {
                    headline: &product::t(headline),
                    code,
                    detail,
                })
                .into_owned()
            };
            let proxy = product::t(Said::ProviderProxyUnreachable {
                proxy: "http://127.0.0.1:7890",
            });
            let detail = product::t(Said::ProviderErrorDetail {
                detail: "failed to create underlying connection",
            });
            let cases: Vec<(String, &str)> = vec![
                (
                    http(Said::ProviderApiKeyRejected, 401, "Incorrect API key"),
                    "/provider",
                ),
                (http(Said::ProviderBalanceEmpty, 402, ""), "/model"),
                (
                    product::t(Said::ProviderCodingPlanMissing).into_owned(),
                    "/login",
                ),
                (
                    product::t(Said::ChatEndpointNotFound {
                        code: 404,
                        url: "https://x/chat/completions",
                        suggestion: Some("https://x/v1"),
                        detail: "not found",
                    })
                    .into_owned(),
                    "https://x/v1",
                ),
                (
                    product::t(Said::ChatModelUnavailable {
                        code: 404,
                        detail: "No endpoints found",
                    })
                    .into_owned(),
                    "/model",
                ),
                (
                    product::t(Said::ChatNotAnEventStream {
                        url: "https://x/chat/completions",
                        content_type: "text/html",
                        head: "<!doctype html>",
                        suggestion: None,
                    })
                    .into_owned(),
                    "base_url",
                ),
                (
                    format!("open failed: {proxy}{detail}"),
                    "/proxy",
                ),
                (
                    product::t(Said::ProviderContentBlocked {
                        output: Some(true),
                        detail: "data_inspection_failed",
                    })
                    .into_owned(),
                    "/model",
                ),
                (
                    product::t(Said::ProviderBodyTooLarge {
                        actual: 30,
                        limit: 20,
                    })
                    .into_owned(),
                    "/compact",
                ),
                (
                    format!(
                        "HTTP 400: tools are not supported\n{}",
                        product::t(Said::ProviderNeedsResponses { model: "m-1" })
                    ),
                    "openai-responses",
                ),
                (
                    format!(
                        "{}\nerror decoding response body",
                        product::t(Said::StreamRecoveryUnsafeTools)
                    ),
                    "",
                ),
                (
                    "open failed: builder error: relative URL without a base".into(),
                    "http://",
                ),
                ("HTTP 404: 404 page not found".into(), "base_url"),
                ("HTTP 413: Payload Too Large".into(), "/compact"),
                (
                    "open failed: error sending request for url (https://x/): invalid peer certificate: UnknownIssuer".into(),
                    "/provider",
                ),
            ];
            for (error, names) in &cases[..cases.len() - 1] {
                let said = advice(error);
                assert!(!said.contains(&general), "{error} → {said}");
                assert!(said.contains(names), "{error} → {said}");
                assert!(!said.contains("underlying connection"), "{said}");
                assert_eq!(said.lines().count(), 1, "{said}");
            }
            assert!(advice(&cases[cases.len() - 1].0).contains(&*t(Msg::ProviderCertificateFailed)));
            // The same on a Chinese Windows, which says it in its own language.
            let windows = "open failed: error sending request for url (https://x/): client error (Connect): 证书链是由不受信任的颁发机构颁发的。 (os error -2146893019)";
            assert!(advice(windows).contains(&*t(Msg::ProviderCertificateFailed)));
        }
    }

    #[test]
    fn the_original_error_follows_unless_it_was_already_said() {
        let _guard = crate::test_lock();
        let error = "HTTP 401: invalid API key";
        let said = advice_with_original(error);
        let (told, original) = said.split_once('\n').unwrap();
        assert_eq!(told, advice(error));
        assert!(original.ends_with(error), "{said}");
        let explained = product::t(Said::StreamRecoveryNoProgress).into_owned();
        assert_eq!(advice_with_original(&explained), explained);
        let long = advice_with_original(&format!("HTTP 400: {}", "word ".repeat(4_000)));
        assert!(long.chars().count() < 1_100, "{}", long.len());
    }

    /// What has no name here is told in the service's own words, when they are
    /// words; a page or a raw object stays behind the click.
    #[test]
    fn an_unnamed_failure_quotes_the_service() {
        let _guard = crate::test_lock();
        for (error, words) in [
            (
                "HTTP 400: [invalid_request_error] Invalid parameter: temperature",
                "Invalid parameter: temperature",
            ),
            (
                "provider error: the widget is on fire\nat line 3",
                "the widget is on fire",
            ),
        ] {
            let said = advice(error);
            assert!(said.contains(words), "{said}");
            assert!(!said.contains("line 3") && !said.contains('['), "{said}");
        }
        for error in [
            "HTTP 400: {\"error\":{\"code\":17}}",
            "HTTP 422: <html><body>no</body></html>",
            "HTTP 400: ",
        ] {
            let said = advice(error);
            assert!(!said.contains(['{', '<']), "{said}");
            assert!(said.contains(&*t(Msg::ProviderCheckRequest)), "{said}");
        }
        let long = advice(&format!("HTTP 400: {}", "word ".repeat(400)));
        assert!(long.chars().count() < 320, "{long}");
    }
}
