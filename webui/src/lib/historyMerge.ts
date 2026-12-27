import type { MsgPart } from './toolRows.ts';

interface HistoryRow {
  role: string;
  parts: MsgPart[];
  ts?: number;
  turnId?: number;
  turnAnchorId?: string;
}

/** How far the clock of the machine that keeps the history may run behind. */
const CLOCK_SLACK_MS = 5000;

const words = (row: HistoryRow) => row.parts
  .map(part => part.kind === 'text' ? part.text : '').join('')
  .replace(/\[Image #\d+\]/gi, '').trim();

/** The conversation was still being read when a message was sent (`anchorId`):
 * what was read goes above that message, and everything from it on stays as the
 * page has it. The read may already hold the message, which must not show twice. */
export function historyAboveTurn<T extends HistoryRow>(loaded: T[], current: readonly T[], anchorId: string): T[] {
  const from = current.findIndex(row => row.turnAnchorId === anchorId);
  if (from < 0) return loaded;
  const sent = current[from];
  const text = words(sent);
  const lastUser = loaded.reduce((last, row, index) => row.role === 'user' ? index : last, -1);
  const known = loaded.findIndex((row, index) => {
    if (row.role !== 'user') return false;
    if (row.turnId != null && sent.turnId != null) return row.turnId === sent.turnId;
    if (words(row) !== text) return false;
    if (row.ts != null && sent.ts != null) return row.ts >= sent.ts - CLOCK_SLACK_MS;
    // No time to go by: only an unanswered last message can be this one.
    return index === lastUser && !loaded.slice(index + 1).some(reply => reply.ts != null);
  });
  return [...(known < 0 ? loaded : loaded.slice(0, known)), ...current.slice(from)];
}
