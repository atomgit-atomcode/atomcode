import type { MsgPart } from './toolRows.ts';
import { shouldShowToolRow, stepFailed } from './toolRuns.ts';
import { joinedMessages, selfStartedTurns } from './turnBoundary.ts';

export interface ProcessMessage {
  role: 'user' | 'assistant' | 'system';
  parts: MsgPart[];
  ts?: number;
  sourceSeq?: number;
  turnId?: number;
  joinsTurn?: boolean;
  turnAnchorId?: string;
  turnStop?: string;
  /** The browser-local id of a reply streamed here. */
  replyId?: string;
  selfStarted?: boolean;
  /** How long a turn without a message of its own ran. */
  turnDuration?: number;
  retryDiagnostics?: string[];
  archiveKey?: string;
  retainedHistory?: boolean;
  processSummary?: ReturnType<typeof processSummary>;
}

// Older display rows appended a connection failure as a separate final
// paragraph. Keep such partial replies open, without classifying prose as
// an error or changing how it renders. New failures use notice parts.
function hasLegacyDisconnect(text: string): boolean {
  if (!text.endsWith(']')) return false;
  const start = text.lastIndexOf('\n\n[');
  return start >= 0 && (text.startsWith('[WebUI 与 AtomCode 服务通信失败: ', start + 2)
    || text.startsWith('[WebUI communication with the AtomCode service failed: ', start + 2));
}

/** Small, browser-only archive metadata. Never use preview text as an answer. */
export function processSummary(message: ProcessMessage) {
  let finalStart = 0;
  let tools = 0;
  let looks = 0;
  let failed = 0;
  let said = false;
  let firstTool: string | undefined;
  // A step the person stopped did not fail.
  const stopped = message.turnStop === 'cancelled';
  let unsafe = Boolean(message.turnStop && !['finished', 'stopped', 'completed', 'end_turn', 'stop'].includes(message.turnStop));
  message.parts.forEach((part, index) => {
    if (part.kind !== 'text') finalStart = index + 1;
    if (part.kind === 'tool') {
      firstTool ??= part.tool.id;
      const broke = stepFailed(part.tool) && !(stopped && part.tool.status === 'incomplete');
      if (broke) failed++;
      // Looking in on a job that is going well is not one more thing done, and
      // nor is it while the look lasts: the count would go up and down again.
      if (part.tool.name === 'bash_poll' && part.tool.status !== 'waiting_approval' && !broke) looks++;
      else if (shouldShowToolRow(part.tool)) tools++;
      if (['pending', 'waiting_approval', 'incomplete'].includes(part.tool.status)) unsafe = true;
    } else {
      if (part.text.trim()) said = true;
      if (part.kind !== 'text' || hasLegacyDisconnect(part.text)) unsafe = true;
    }
  });
  return { tools, looks, failed, said, firstTool, unsafe, finalStart, parts: message.parts.length,
    hasAnswer: message.parts.slice(finalStart).some(part => part.kind === 'text' && Boolean(part.text.trim())) };
}
export interface TurnProcess {
  key: string;
  /** Its first row on the page, a reply or a message sent into it. */
  first: number;
  last: number;
  /** Where the last thing was said before the person first spoke in between. It
   * stays with the answer: what they said was said to it. */
  before?: number;
  finalParts: MsgPart[];
  tools: number;
  /** Looks at a background job, which are behind the row but not counted. */
  looks: number;
  failed: number;
  /** Whether anything was said in it. */
  said: boolean;
  steps: number;
  duration?: number;
  retryDiagnostics?: string[];
  /** Over, with an answer of its own: the rest may leave the page. */
  foldable: boolean;
  /** Still being worked on, and since when. */
  running: boolean;
  startedAt?: number;
  /** The person stopped it. */
  stopped: boolean;
}

/** What of a turn is on the page: its answer, what was said without the steps,
 * or all of it. */
export type ProcessView = 'answer' | 'words' | 'all';

/** What the reader chose for a turn. `words` is kept for one that finished
 * while they were reading it: nothing they were on may go away. */
export type ProcessChoice = boolean | 'words';

/** Whether there is anything behind the row of a turn. */
export function hasProcessRow(process: TurnProcess): boolean {
  return process.foldable || process.tools > 0 || process.looks > 0;
}

/** Steps are never on the page unasked. What was said stays while the turn has
 * no answer to stand for it. */
export function processView(process: TurnProcess, choice: ProcessChoice): ProcessView {
  if (choice === true) return 'all';
  return process.foldable && !choice ? 'answer' : 'words';
}

/** What was said last in a message, without its steps. */
export function lastWords(parts: readonly MsgPart[]): MsgPart[] {
  const said = parts.filter(part => part.kind === 'text' && part.text.trim());
  return said.slice(-1);
}

/** Never a row number: earlier pages arriving would rename every turn, and
 * whatever the reader had opened in one would close. */
function turnIdentity(user: ProcessMessage | undefined, timestamps: Map<number, number>,
  selfStarted?: ProcessMessage, end?: number) {
  if (selfStarted) return `self-${selfStarted.replyId ?? end ?? ''}`;
  if (user?.sourceSeq != null) return `seq-${user.sourceSeq}`;
  if (user?.turnAnchorId) return user.turnAnchorId;
  if (user?.turnId != null) return `turn-${user.turnId}`;
  if (user?.ts == null) return `until-${end ?? ''}`;
  // Older history may only have a timestamp. Keep that anchor stable when
  // earlier pages arrive, while distinguishing turns with the same clock.
  const occurrence = timestamps.get(user.ts) ?? 0;
  timestamps.set(user.ts, occurrence + 1);
  return `time-${user.ts}-${occurrence}`;
}

/** Presentation only. Keep the last answer after the last tool outside the
 * disclosure; never infer a final answer from a tool-only or interrupted tail. */
export function turnProcesses(messages: readonly ProcessMessage[], running = false): Map<number, TurnProcess> {
  const result = new Map<number, TurnProcess>();
  const timestamps = new Map<number, number>();
  const names = new Map<string, number>();
  const selfStarted = selfStartedTurns(messages), joined = joinedMessages(messages);
  let start = 0;
  while (start < messages.length) {
    let end = start + 1;
    while (end < messages.length && !selfStarted.has(end)
      && (messages[end].role !== 'user' || messages[end].retainedHistory || joined.has(end))) end++;
    const user = messages[start].role === 'user' ? messages[start] : undefined;
    const indexes: number[] = [], spoken: number[] = [];
    let before: number | undefined;
    let tools = 0;
    let looks = 0;
    let failed = 0;
    let said = false;
    let parts = 0;
    let retryDiagnostics: string[] | undefined;
    let tailSummary: ReturnType<typeof processSummary> | undefined;
    let firstTool: string | undefined;
    let unsafe = false;
    for (let i = start; i < end; i++) {
      const message = messages[i];
      if (joined.has(i)) spoken.push(i);
      if (message.role !== 'assistant') continue;
      indexes.push(i);
      if (message.retryDiagnostics?.length) {
        (retryDiagnostics ??= []).push(...message.retryDiagnostics);
      }
      const summary = message.processSummary ?? processSummary(message);
      tailSummary = summary;
      parts += summary.parts ?? 0;
      tools += summary.tools ?? 0;
      looks += summary.looks ?? 0;
      failed += summary.failed ?? 0;
      said ||= summary.said ?? false;
      if (summary.said && !spoken.length) before = i;
      firstTool ??= summary.firstTool;
      unsafe ||= summary.unsafe;
    }
    const last = indexes[indexes.length - 1];
    // Every turn consumes a timestamp occurrence, process or not, so a later
    // same-clock key cannot shift when an earlier turn gains its first tool.
    const identity = turnIdentity(user, timestamps, selfStarted.has(start) ? messages[start] : undefined,
      last != null ? messages[last].ts : undefined);
    if (last != null && tailSummary) {
      const tail = messages[last];
      const finalStart = tailSummary.finalStart;
      const finalParts = tail.archiveKey ? [] : tail.parts.slice(finalStart);
      const hasAnswer = tailSummary.hasAnswer && (!tail.archiveKey || Boolean(tail.processSummary));
      const hasProcess = indexes.length > 1 || finalStart > 0;
      if (hasProcess) {
        const name = `${identity}/${firstTool ?? 'text'}`;
        const same = names.get(name) ?? 0;
        names.set(name, same + 1);
        const group: TurnProcess = {
          key: same ? `${name}/${same}` : name,
          first: Math.min(indexes[0], spoken[0] ?? last), last, before: spoken.length ? before : undefined, finalParts, tools, looks, failed, said, retryDiagnostics, steps: parts - tailSummary.parts + finalStart,
          // Of a turn kept by an early 5.0 only the end is known, and stands for the start too.
          duration: user?.ts != null && tail.ts != null ? (tail.ts > user.ts ? tail.ts - user.ts : undefined) : tail.turnDuration,
          foldable: hasAnswer && !unsafe && !(running && (end === messages.length || tail.ts == null)),
          running: running && end === messages.length, startedAt: user?.ts,
          stopped: tail.turnStop === 'cancelled',
        };
        for (const index of indexes) result.set(index, group);
        for (const index of spoken) result.set(index, group);
      }
    }
    start = end;
  }
  return result;
}
