/** Navigation is a projection of visible messages, never a second conversation. */
export interface NavigationMessage {
  role: string;
  ts?: number;
  turnId?: number;
  parts: readonly { kind: string; text?: string }[];
  retainedHistory?: boolean;
  images?: readonly unknown[];
  pendingSteerId?: string;
  joinsTurn?: boolean;
}
export interface TurnNavigationItem {
  key: string;
  ts?: number;
  turnId?: number;
  messageIndex: number;
  endIndex: number;
  user: string;
  assistant: string;
  retained: boolean;
  pending: boolean;
  /** It came while this page was open, so its time is by the clock of the page. */
  seenLive?: boolean;
}
/** How far that clock may be from the one of the record. */
const CLOCK_SLACK_MS = 5000;
export function navigationSummary(text: string, limit = 160): string {
  const plain = text.trimStart().slice(0, Math.max(512, limit * 8)).replace(/\s+/g, ' ').trim();
  return plain.length > limit ? `${plain.slice(0, limit)}…` : plain;
}
/** How a reply opens, as text: its first three lines without the Markdown marks.
 * Line breaks stay, so a heading does not run into what follows it. */
export function replyOpening(text: string): string {
  const lines = text.slice(0, 2048).split('\n').map(line => line.trim())
    .filter(line => !line.startsWith('```') && /[\p{L}\p{N}]/u.test(line));
  const opening = lines.slice(0, 3).map(line => line.replace(/^#+\s*/, '').replace(/\*\*|`/g, '')).join('\n');
  return lines.length > 3 ? `${opening}…` : opening;
}
/** When a prompt was sent: the time, and the date with it for another day. */
export function navigationTime(at: number | undefined, now = Date.now()): string {
  const sent = new Date(at || NaN);
  if (Number.isNaN(sent.getTime())) return '';
  const two = (n: number) => String(n).padStart(2, '0');
  const time = `${two(sent.getHours())}:${two(sent.getMinutes())}`;
  return sent.toDateString() === new Date(now).toDateString() ? time
    : `${two(sent.getMonth() + 1)}-${two(sent.getDate())} ${time}`;
}
function textOf(message: NavigationMessage): string {
  let result = '';
  for (const part of message.parts) {
    if (part.kind === 'text' && part.text) result += part.text.slice(0, 240);
    if (result.length >= 240) break;
  }
  return navigationSummary(result);
}
export function deriveTurnNavigation(messages: readonly NavigationMessage[], pendingIds: ReadonlySet<string> = new Set()): TurnNavigationItem[] {
  const turns: TurnNavigationItem[] = [];
  messages.forEach((message, index) => {
    if (message.role === 'user') {
      turns.push({ ts: message.ts, turnId: message.turnId, key: `message-${index}`, messageIndex: index, endIndex: index,
        user: textOf(message), assistant: '', retained: !!message.retainedHistory,
        pending: message.pendingSteerId !== undefined && pendingIds.has(message.pendingSteerId),
        ...(message.joinsTurn === undefined ? {} : { seenLive: true }) });
    } else if (turns.length) {
      const turn = turns[turns.length - 1];
      turn.endIndex = index;
      // The last reply is the answer; what came before it was said on the way.
      if (message.role === 'assistant') {
        const last = message.parts.reduce((said, part) => part.kind === 'text' && part.text?.trim() ? part.text : said, '');
        if (last) turn.assistant = replyOpening(last);
      }
    }
  });
  return turns;
}
/** Fixed-height rail rows keep DOM size independent of session length. */
export function turnWindow(count: number, scrollTop: number, height: number, pitch: number) {
  const start = Math.max(0, Math.min(count, Math.floor(Math.max(0, scrollTop) / pitch) - 6));
  const end = Math.min(count, Math.ceil((Math.max(0, scrollTop) + height) / pitch) + 6);
  return { start, end };
}
/** Last anchor at/before the reading line; O(log turns) DOM measurements. */
export function turnAtReadingLine(count: number, top: (index: number) => number, line: number): number {
  let lo = 0, hi = count;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (top(mid) <= line) lo = mid + 1; else hi = mid;
  }
  return Math.max(0, lo - 1);
}

/** Smooth navigation must not mistake intermediate scroll frames for user intent. */
export function createTurnNavigationIntent() {
  let target: number | null = null;
  let follow = false;
  // Last observed position, so a genuine upward gesture can release `follow`.
  // Without it the held follow answered "still following" for every scroll
  // event, which swallowed the reader's small upward scroll: the reading-intent
  // owner never saw it and the next stream update scrolled back to the bottom.
  let lastTop: number | null = null;
  return {
    jumpTo(top: number) { target = top; follow = false; lastTop = null; },
    followBottom() { target = null; follow = true; lastTop = null; },
    interact() { target = null; follow = false; lastTop = null; },
    onScroll(viewport: { scrollTop: number; scrollHeight: number; clientHeight: number }): boolean | null {
      const movedUp = lastTop !== null && viewport.scrollTop < lastTop - 0.5;
      lastTop = viewport.scrollTop;
      if (follow) {
        // A hand on the wheel outranks the held follow (content growth does not:
        // it leaves scrollTop alone). Fall through so the caller stops following.
        if (movedUp) { follow = false; return false; }
        if (viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight <= 2) follow = false;
        return true;
      }
      if (target !== null) {
        if (!Number.isFinite(target) || Math.abs(viewport.scrollTop - target) > 2) return false;
        target = null;
      }
      return null; // Delegate ordinary scroll and browser restoration to their existing owner.
    },
  };
}

export interface ArchivedNavigationTurn {
  user_truncated?: boolean;
  turn_id: number;
  user: string;
  started_at?: number;
  undone: boolean;
}

/** Match by server turn ID when known. Older messages use timestamps or
 * unambiguous legacy previews. Retained prompts use their original record. */
export function mergeTurnNavigation<T extends ArchivedNavigationTurn>(records: readonly T[], items: readonly TurnNavigationItem[]) {
  const counts = new Map<string, number>();
  for (const record of records) if (!record.undone) {
    const text = navigationSummary(record.user);
    counts.set(text, (counts.get(text) ?? 0) + 1);
  }
  const byId = new Map<number, number[]>();
  const byTime = new Map<number, number[]>();
  const byText = new Map<string, number[]>();
  items.forEach((item, index) => {
    if (item.retained) return;
    if (item.turnId != null) {
      byId.set(item.turnId, [...(byId.get(item.turnId) ?? []), index]);
      return;
    }
    if (item.ts != null) byTime.set(item.ts, [...(byTime.get(item.ts) ?? []), index]);
    byText.set(item.user, [...(byText.get(item.user) ?? []), index]);
  });
  const covered = new Set<number>();
  const entries = records.map(record => {
    const text = navigationSummary(record.user);
    let matches = byId.get(record.turn_id) ?? (record.started_at != null ? byTime.get(record.started_at) : undefined);
    if (!matches?.length && !record.user_truncated && counts.get(text) === 1) {
      matches = (byText.get(text) ?? []).filter(index => record.started_at == null || items[index].ts == null);
    }
    // The server names no turn with what was typed in the terminal.
    if (!matches?.length && record.started_at != null) {
      matches = items.flatMap((item, index) => item.seenLive && item.turnId == null && item.user === text && !covered.has(index)
        && Math.abs((item.ts ?? 0) - record.started_at!) <= CLOCK_SLACK_MS ? [index] : []).slice(0, 1);
    }
    // Messages sent into the running turn carry its ID too. The record is of the first.
    if (matches && matches.length > 1) {
      const opener = matches.find(index => record.started_at != null && items[index].ts === record.started_at)
        ?? matches.find(index => items[index].user === text);
      matches = opener === undefined ? [] : [opener];
    }
    const live = !record.undone && matches?.length === 1 && !covered.has(matches[0]) ? matches[0] : -1;
    if (live >= 0) covered.add(live);
    return { record: record as T | null, live };
  });
  items.forEach((item, live) => {
    if (!covered.has(live) && !(records.length && item.retained)) entries.push({ record: null, live });
  });
  // A live item absent from a stale/compacted archive can be older than the
  // archive's last record. Appending it blindly puts an old prompt at the end
  // and makes the bottom marker point at the penultimate rail entry.
  const time = (entry: typeof entries[number]) =>
    entry.record?.started_at ?? (entry.live >= 0 ? items[entry.live].ts : undefined);
  // Keep unknown-time legacy entries in their existing slots, rather than
  // inventing dates or using a non-transitive comparison with timed entries.
  const timed = entries.filter(entry => time(entry) != null)
    .sort((a, b) => time(a)! - time(b)!);
  let cursor = 0;
  return entries.map(entry => time(entry) == null ? entry : timed[cursor++]);
}

/** Read the first turn whose content has not ended above the reading line.
 * A gap before the next prompt belongs to that upcoming turn, not the old one. */
export function turnAtReadingSpan(spans: readonly { index: number; bottom: number }[], line: number): number | null {
  return spans.find(span => span.bottom > line)?.index ?? spans[spans.length - 1]?.index ?? null;
}
