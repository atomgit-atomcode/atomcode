//! Presentation only: preserve original errors and retry policy unchanged.
use crate::block::{hash_of, Content, ContentHash, RenderCtx};
use crate::content::NoticeBlock;
use crate::frame::Line;
use crate::i18n::{t, Msg};
use std::sync::Arc;

pub(crate) use atomcode_i18n::provider_error::{
    advice, advises_context_full, continues_by_itself, is_unfinished_run, reason,
};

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

    fn plain(lines: Vec<Line>) -> String {
        lines.iter().map(Line::plain).collect::<Vec<_>>().join("\n")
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
