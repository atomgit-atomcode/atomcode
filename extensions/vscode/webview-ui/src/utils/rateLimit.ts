import type { MsgKey } from '../i18n';
import type { RateLimitNotice } from '../state/types';

type Translate = (key: MsgKey, params?: Record<string, string | number>) => string;

function compactDuration(secs: number): string {
  if (secs >= 3600) return `${Math.floor(secs / 3600)}h${Math.floor((secs % 3600) / 60)}m`;
  if (secs >= 60) return `${Math.floor(secs / 60)}m`;
  return `${secs}s`;
}

/** The daemon either sleeps and retries by itself, or has stopped the turn: say which. */
export function rateLimitText(notice: RateLimitNotice, t: Translate): string {
  const secs = notice.secsUntilReset;
  if (notice.autoResuming) {
    return secs === undefined
      ? t('stream.rateLimitedWaiting')
      : t('stream.rateLimitedRetrying', { seconds: secs });
  }

  // Only a plan-quota pause carries a window label or reset time. Any other 429 must not
  // be described as an exhausted window; it shows the provider's own reason instead.
  // The label itself is a server-written sentence, so it is a signal here, not text.
  const isQuotaWindow = !!notice.resetLabel || !!notice.resetAtDisplay;
  const reason = notice.serverMessage?.trim();
  const parts = [
    isQuotaWindow ? t('stream.rateLimitedQuota') : t('stream.rateLimitedPaused'),
  ];
  if (!isQuotaWindow && reason) parts.push(reason);
  if (notice.resetAtDisplay) {
    parts.push(t('stream.rateLimitedResetAt', { time: notice.resetAtDisplay }));
  } else if (secs !== undefined) {
    parts.push(t('stream.rateLimitedResetIn', { duration: compactDuration(secs) }));
  }
  return parts.join(' · ');
}
