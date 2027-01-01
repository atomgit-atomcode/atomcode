import type { CommandResult, CompactEnding } from '../api';
import type { MsgKey } from '../i18n';

type Say = (key: MsgKey, vars?: Record<string, string | number>) => string;

function done(t: Say, removed: number, before: number, after: number): string {
  return removed > 0
    ? t('cmd.compact.done', { n: removed, before, after })
    : t('cmd.compact.shortened', { before, after });
}

/** What the page says when a compaction on the live stream ends. */
export function liveCompactNotices(ending: CompactEnding, t: Say): string[] {
  const { stopped, diagnostic, result } = ending;
  if (stopped) return [t('cmd.compact.stopped')];
  if (diagnostic) return [diagnostic];
  switch (result?.kind) {
    case 'nothing': return [t('cmd.compact.none')];
    case 'interrupted': return [t('cmd.compact.interrupted')];
    case 'done': return [done(t, result.removed, result.before, result.after)];
    default: return [];
  }
}

/** What the page says for a `/compact` the daemon ran without a live runtime. */
export function commandCompactNotices(result: Extract<CommandResult, { kind: 'compact' }>, t: Say): string[] {
  const ending = result.diagnostic
    ?? (result.applied ? done(t, result.removed_messages, result.before_tokens, result.after_tokens)
      : t(result.stopped ? 'cmd.compact.stopped' : 'cmd.compact.none'));
  return result.notice ? [result.notice, ending] : [ending];
}
