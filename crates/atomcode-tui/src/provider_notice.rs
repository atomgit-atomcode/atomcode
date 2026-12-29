//! Presentation only: preserve original errors and retry policy unchanged.
use crate::block::{hash_of, Content, ContentHash, RenderCtx};
use crate::content::NoticeBlock;
use crate::frame::Line;
use crate::i18n::{t, Msg};
use std::sync::Arc;

fn authentication_expired(error: &str) -> bool {
    use atomcode_i18n::product::{t_with, Locale, Msg};
    // The provider's terminal auth error has no HTTP prefix. Match only its
    // known headline, including persisted errors from the other UI language.
    let error = error
        .trim()
        .strip_prefix("provider error: ")
        .unwrap_or(error.trim());
    [Locale::En, Locale::ZhCn]
        .into_iter()
        .any(|locale| error == t_with(locale, Msg::ChatAuthExpired))
}

/// The localized headline of a refreshed credential being refused, without the
/// server's own words (those stay in the expandable detail).
fn fresh_credential_rejected(error: &str) -> Option<String> {
    use atomcode_i18n::product::{t, t_with, Locale, Msg};
    let error = error
        .trim()
        .strip_prefix("provider error: ")
        .unwrap_or(error.trim());
    let headline = Msg::ChatFreshAuthRejected { detail: "" };
    [Locale::En, Locale::ZhCn]
        .into_iter()
        .any(|locale| error.starts_with(t_with(locale, headline.clone()).trim_end()))
        .then(|| {
            let text = t(headline).into_owned();
            // Drop the trailing "The server said:" label along with its value.
            let end = text.trim_end().trim_end_matches([':', '：']);
            #[allow(
                clippy::string_slice,
                reason = "`rfind` gives a boundary, and the cut is that character's end"
            )]
            let sentence = end.rfind(['。', '.']).map_or(end, |at| {
                &end[..at + end[at..].chars().next().map_or(0, char::len_utf8)]
            });
            sentence.to_string()
        })
}

fn status(error: &str) -> Option<u16> {
    // Read an explicit outer status, never digits in model names or stack traces.
    let error = error
        .trim()
        .strip_prefix("provider error: ")
        .unwrap_or(error.trim());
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
    let detail = error
        .trim()
        .trim_start_matches("provider error: ")
        .trim_start_matches("open failed: ");
    detail.starts_with("could not refresh system proxy settings: ")
        || detail == "system proxy refresh timed out"
}

fn model_proxy_failed(error: &str) -> bool {
    let detail = error
        .trim()
        .trim_start_matches("provider error: ")
        .trim_start_matches("open failed: ");
    use atomcode_i18n::product::Msg;
    detail.starts_with("model proxy misconfigured: ")
        || says(detail, |mark| Msg::ProviderModelProxyUnreachable {
            address: mark,
        })
}

/// Whether `error` holds what the product's table says for `msg`, in whichever
/// language it was written: the part before its filled-in value, which `msg` is
/// given a stand-in for.
fn says(error: &str, msg: impl for<'a> Fn(&'a str) -> atomcode_i18n::product::Msg<'a>) -> bool {
    use atomcode_i18n::product::{t_with, Locale};
    const MARK: &str = "\u{1}";
    [Locale::En, Locale::ZhCn].into_iter().any(|locale| {
        let said = t_with(locale, msg(MARK));
        said.split(MARK)
            .next()
            // An entry may end in a space for the details that follow, and `error`
            // may have come without any.
            .map(str::trim_end)
            .is_some_and(|lead| !lead.is_empty() && error.contains(lead))
    })
}

/// The overflow ladder gave up. Its own words, kept as the diagnostic, say so;
/// every way it ends carries them, whatever the service answered before.
pub(crate) fn context_full(error: &str) -> bool {
    error.contains("Run /compact to summarize earlier turns")
}

/// Whether `text` is what [`advice`] says about a full context, in whichever
/// language it was drawn.
pub(crate) fn advises_context_full(text: &str) -> bool {
    use atomcode_i18n::{screen::t_with, Locale};
    [Locale::En, Locale::ZhCn]
        .into_iter()
        .any(|locale| text.starts_with(&*t_with(locale, Msg::ContextFull)))
}

/// Whether `detail` is the harness saying that it goes on by itself: continuing
/// a broken reply, or resending after a reasoning loop. In whichever language it
/// was written.
pub(crate) fn continues_by_itself(detail: &str) -> bool {
    use atomcode_i18n::product::{t_with, Locale, Msg};
    // Sessions saved before the notice was translated hold the Chinese one.
    [Locale::En, Locale::ZhCn].into_iter().any(|locale| {
        if detail == t_with(locale, Msg::ReasoningLoopRetry) {
            return true;
        }
        let said = t_with(
            locale,
            Msg::StreamRecoveryRetry {
                attempt: 1,
                max_recoveries: 1,
                delay_secs: 1,
            },
        );
        said.split('1')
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

pub(crate) fn reason(error: &str) -> String {
    if context_full(error) {
        return t(Msg::ContextFull).into_owned();
    }
    if authentication_expired(error) {
        return atomcode_i18n::product::t(atomcode_i18n::product::Msg::ChatAuthExpired)
            .into_owned();
    }
    if let Some(headline) = fresh_credential_rejected(error) {
        return headline;
    }
    let lower = error.to_ascii_lowercase();
    let code = status(error);
    let msg = match code {
        Some(401) => Msg::ProviderAuthenticationFailed,
        Some(403) => Msg::ProviderAccessDenied,
        Some(429) => Msg::ProviderRateLimitError,
        Some(503) => Msg::ProviderUnavailable,
        Some(500 | 502 | 504) => {
            if lower.contains("overloaded") {
                Msg::ProviderBusy
            } else {
                Msg::ProviderUnavailable
            }
        }
        None if partial_reply_preserved(error) => Msg::ProviderPartialReply,
        None if system_proxy_refresh_failed(error) => Msg::ProviderSystemProxyReadFailed,
        None if model_proxy_failed(error) => Msg::ProviderModelProxyFailed,
        None if lower.contains("without sending tls close_notify") => Msg::ProviderTlsInterrupted,
        None if headers_late(error) || lower.contains("stream idle timeout") => {
            Msg::ProviderResponseTimeout
        }
        // i18n-exempt: protocol marker, classified not shown
        None if lower.contains("connection timed out") || error.contains("等待首字节超过") => {
            Msg::ProviderConnectionTimeout
        }
        None if lower.contains("overloaded") => Msg::ProviderBusy,
        None if [
            "connection refused",
            "connection reset",
            "dns error",
            "failed to lookup",
            "error sending request",
        ]
        .iter()
        .any(|s| lower.contains(s)) =>
        {
            Msg::ProviderConnectionError
        }
        _ => Msg::ProviderUnknownError,
    };
    let reason = t(msg).into_owned();
    match code {
        Some(status) => t(Msg::ProviderErrorStatus {
            reason: &reason,
            status,
        })
        .into_owned(),
        None => reason,
    }
}

/// Whether the service was reached and sent no response headers in time.
fn headers_late(error: &str) -> bool {
    use atomcode_i18n::product::Msg;
    says(error, |mark| Msg::ProviderHeadersLate { waited: mark })
        || says(error, |mark| Msg::ProviderHeadersBudgetSpent {
            waited: mark,
        })
}

fn partial_reply_preserved(error: &str) -> bool {
    let error = error
        .trim()
        .strip_prefix("provider error: ")
        .unwrap_or(error.trim());
    says(error, |_| atomcode_i18n::product::Msg::ProviderReplyInterrupted)
        // i18n-exempt: what older sessions hold, classified not shown
        || error.starts_with("响应中断:为避免重复输出或工具执行,未自动重放;已保留可安全保存的部分回复。")
}

pub(crate) fn advice(error: &str) -> String {
    if context_full(error) {
        return format!("{} {}", t(Msg::ContextFull), t(Msg::ContextFullAdvice));
    }
    if authentication_expired(error) || fresh_credential_rejected(error).is_some() {
        return reason(error);
    }
    let action = match status(error) {
        Some(401) => Msg::ProviderCheckCredentials,
        Some(403) => Msg::ProviderCheckAccess,
        None if partial_reply_preserved(error) => Msg::ProviderContinueReply,
        None if system_proxy_refresh_failed(error) => Msg::ProviderCheckSystemProxy,
        None if model_proxy_failed(error) => Msg::ProviderCheckModelProxy,
        None if reason(error) == t(Msg::ProviderConnectionTimeout)
            || reason(error) == t(Msg::ProviderTlsInterrupted) =>
        {
            Msg::ProviderCheckConnection
        }
        None if reason(error) == t(Msg::ProviderResponseTimeout) => Msg::ProviderTryAgain,
        _ if reason(error) == t(Msg::ProviderConnectionError) => Msg::ProviderCheckConnection,
        Some(429 | 500 | 502 | 503 | 504) => Msg::ProviderTryAgain,
        None if error.to_ascii_lowercase().contains("overloaded") => Msg::ProviderTryAgain,
        _ => Msg::ProviderCheckRequest,
    };
    let mut text = format!("{} {}", reason(error), t(action));
    let lower = error.to_ascii_lowercase();
    if lower.contains("no fallback model group found") {
        text.push(' ');
        text.push_str(&t(Msg::ProviderNoFallback));
    }
    if let Some(secs) = asked_to_wait(error) {
        text.push(' ');
        text.push_str(&t(Msg::ProviderRetryAfter { secs }));
    }
    text
}

/// One expandable diagnostic group per provider request. Routine retries have
/// no folded rows; /errors still exposes every original failure.
#[derive(Debug)]
pub(crate) struct RetryBlock {
    pub detail: String,
}
impl Content for RetryBlock {
    fn kind(&self) -> &'static str {
        "provider_diagnostic"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&["retry_group", &self.detail])
    }
    fn summary_lines(&self, _ctx: &RenderCtx) -> Vec<Line> {
        Vec::new()
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mut lines = self.summary_lines(ctx);
        lines.extend(
            NoticeBlock {
                detail: self.detail.clone(),
            }
            .lines(ctx),
        );
        lines
    }
}

/// The summary is localized on replay; the full diagnostic stays byte-for-byte intact.
#[derive(Debug)]
pub(crate) struct DiagnosticBlock {
    pub summary: Arc<dyn Content>,
    pub detail: String,
}
impl Content for DiagnosticBlock {
    fn kind(&self) -> &'static str {
        "provider_diagnostic"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[
            "provider_diagnostic",
            &self.summary.content_hash().to_string(),
            &self.detail,
        ])
    }
    fn summary_lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mut lines = self.summary.lines(ctx);
        if self.summary.kind() == "turn_end" {
            lines.extend(
                NoticeBlock {
                    detail: t(Msg::ProviderErrorDetails).into_owned(),
                }
                .lines(ctx),
            );
        }
        lines
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mut lines = self.summary_lines(ctx);
        lines.extend(
            NoticeBlock {
                detail: self.detail.clone(),
            }
            .lines(ctx),
        );
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Presentation, Showing};

    /// A session keeps what it was told in the language of that day; reading it
    /// later in the other language must not change what it means.
    #[test]
    fn a_saved_notice_is_understood_in_either_language() {
        use atomcode_i18n::{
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

    fn plain(lines: Vec<Line>) -> String {
        lines.iter().map(Line::plain).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn a_model_proxy_failure_names_the_setting_to_check() {
        for error in [
            "open failed: 无法通过模型代理 http://h:1 连接模型服务。详情: error sending request",
            "provider error: model proxy misconfigured: the model proxy has no address",
        ] {
            assert_eq!(reason(error), t(Msg::ProviderModelProxyFailed));
            assert!(advice(error).contains("/config"));
        }
    }

    #[test]
    fn transport_summaries_preserve_the_phase_and_recovery_action() {
        let tls = "open failed: peer closed connection without sending TLS close_notify";
        assert_eq!(reason(tls), t(Msg::ProviderTlsInterrupted));
        let timeout = "open failed: Connection timed out (os error 110)";
        assert_eq!(reason(timeout), t(Msg::ProviderConnectionTimeout));
        for timeout in [
            "open failed: 等待模型服务响应头超过 300s",
            "等待模型服务响应头超时：连接与重试累计等待已达到 600s，请稍后重试",
        ] {
            assert_eq!(reason(timeout), t(Msg::ProviderResponseTimeout));
            assert!(advice(timeout).contains(&*t(Msg::ProviderTryAgain)));
            assert!(!advice(timeout).contains(&*t(Msg::ProviderCheckConnection)));
        }

        let partial = "响应中断:为避免重复输出或工具执行,未自动重放;已保留可安全保存的部分回复。详情: connection timed out; without sending TLS close_notify";
        assert_eq!(reason(partial), t(Msg::ProviderPartialReply));
        assert!(advice(partial).contains(&*t(Msg::ProviderContinueReply)));
        assert!(!advice(tls).contains(&*t(Msg::ProviderContinueReply)));
        assert!(!advice(timeout).contains("/login"));
        assert_eq!(
            reason("HTTP 401: without sending TLS close_notify"),
            t(Msg::ProviderErrorStatus {
                reason: &t(Msg::ProviderAuthenticationFailed),
                status: 401
            })
        );
        let block = DiagnosticBlock {
            summary: Arc::new(NoticeBlock {
                detail: advice(partial),
            }),
            detail: partial.into(),
        };
        assert!(plain(block.summary_lines(&RenderCtx::bare(100)))
            .contains(&*t(Msg::ProviderContinueReply)));
        assert_eq!(block.detail, partial);
    }

    #[test]
    fn a_continuing_reply_is_not_summed_up_as_a_failure() {
        use atomcode_i18n::product::{t_with, Locale, Msg as ProductMsg};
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
    fn expired_login_keeps_its_action_in_the_folded_summary() {
        use atomcode_i18n::product::{t_with, Locale, Msg as ProductMsg};
        for locale in [Locale::En, Locale::ZhCn] {
            let raw = t_with(locale, ProductMsg::ChatAuthExpired);
            for error in [raw.to_string(), format!("provider error: {raw}")] {
                assert!(reason(&error).contains("/login"));
                assert_eq!(advice(&error), reason(&error));
                let block = DiagnosticBlock {
                    summary: Arc::new(NoticeBlock {
                        detail: advice(&error),
                    }),
                    detail: error.clone(),
                };
                assert!(plain(block.summary_lines(&RenderCtx::bare(80))).contains("/login"));
                assert_eq!(block.detail, error);
            }
        }
        // An arbitrary provider key rejection must not suggest product login.
        assert!(!advice("HTTP 401: invalid API key").contains("/login"));
        assert!(!authentication_expired("server says please /login"));
    }

    #[test]
    fn a_refused_fresh_login_is_not_reported_as_an_expired_one() {
        use atomcode_i18n::product::{t_with, Locale, Msg as ProductMsg};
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

    #[test]
    fn diagnostics_are_compact_by_default_and_retain_the_full_original_error() {
        let raw = "HTTP 503: litellm.ServiceUnavailableError; model_group=lumen-alpha; ".repeat(20);
        let block = DiagnosticBlock {
            summary: Arc::new(NoticeBlock {
                detail: reason(&raw),
            }),
            detail: raw.clone(),
        };
        let ctx = RenderCtx::bare(80);
        assert!(Presentation::default_folds().is_folded(block.kind()));
        let summary = plain(block.summary_lines(&ctx));
        assert!(!summary.contains("litellm"));
        assert!(summary.contains("503"));
        assert!(block.summary_lines(&ctx).len() < 5);
        assert_eq!(block.detail, raw);
        assert!(plain(block.lines(&ctx)).contains("lumen-alpha"));
        let mut presentation = Presentation::default_folds();
        presentation.show_as(block.kind(), Showing::Open);
        assert!(!presentation.is_folded(block.kind()));
    }
}
