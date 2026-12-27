import type { MsgPart } from './toolRows.ts';
import { stepFailed } from './toolRuns.ts';

export interface ProcessMessage {
  role: 'user' | 'assistant' | 'system';
  parts: MsgPart[];
  ts?: number;
  sourceSeq?: number;
  turnId?: number;
  turnAnchorId?: string;
  turnStop?: string;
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
  let failed = 0;
  let firstTool: string | undefined;
  let unsafe = Boolean(message.turnStop && !['finished', 'stopped', 'completed', 'end_turn', 'stop'].includes(message.turnStop));
  message.parts.forEach((part, index) => {
    if (part.kind !== 'text') finalStart = index + 1;
    if (part.kind === 'tool') {
      tools++; firstTool ??= part.tool.id;
      if (stepFailed(part.tool)) failed++;
      if (['pending', 'waiting_approval', 'incomplete'].includes(part.tool.status)) unsafe = true;
    } else if (part.kind !== 'text' || hasLegacyDisconnect(part.text)) unsafe = true;
  });
  return { tools, failed, firstTool, unsafe, finalStart, parts: message.parts.length,
    hasAnswer: message.parts.slice(finalStart).some(part => part.kind === 'text' && Boolean(part.text.trim())) };
}
export interface TurnProcess {
  key: string;
  first: number;
  last: number;
  finalParts: MsgPart[];
  tools: number;
  failed: number;
  steps: number;
  duration?: number;
  retryDiagnostics?: string[];
  foldable: boolean;
}

function turnIdentity(user: ProcessMessage | undefined, start: number, timestamps: Map<number, number>) {
  if (user?.sourceSeq != null) return `seq-${user.sourceSeq}`;
  if (user?.turnAnchorId) return user.turnAnchorId;
  if (user?.turnId != null) return `turn-${user.turnId}`;
  if (user?.ts == null) return `index-${start}`;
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
  let start = 0;
  while (start < messages.length) {
    let end = start + 1;
    while (end < messages.length && (messages[end].role !== 'user' || messages[end].retainedHistory)) end++;
    const user = messages[start].role === 'user' ? messages[start] : undefined;
    // Every turn consumes a timestamp occurrence, process or not, so a later
    // same-clock key cannot shift when an earlier turn gains its first tool.
    const identity = turnIdentity(user, start, timestamps);
    const indexes: number[] = [];
    let tools = 0;
    let failed = 0;
    let parts = 0;
    let retryDiagnostics: string[] | undefined;
    let tailSummary: ReturnType<typeof processSummary> | undefined;
    let firstTool: string | undefined;
    let unsafe = false;
    for (let i = start; i < end; i++) {
      const message = messages[i];
      if (message.role !== 'assistant') continue;
      indexes.push(i);
      if (message.retryDiagnostics?.length) {
        (retryDiagnostics ??= []).push(...message.retryDiagnostics);
      }
      const summary = message.processSummary ?? processSummary(message);
      tailSummary = summary;
      parts += summary.parts ?? 0;
      tools += summary.tools ?? 0;
      failed += summary.failed ?? 0;
      firstTool ??= summary.firstTool;
      unsafe ||= summary.unsafe;
    }
    const last = indexes[indexes.length - 1];
    if (last != null && tailSummary) {
      const tail = messages[last];
      const finalStart = tailSummary.finalStart;
      const finalParts = tail.archiveKey ? [] : tail.parts.slice(finalStart);
      const hasAnswer = tailSummary.hasAnswer && (!tail.archiveKey || Boolean(tail.processSummary));
      const hasProcess = indexes.length > 1 || finalStart > 0;
      if (hasProcess) {
        const group: TurnProcess = {
          key: `${identity}/${firstTool ?? 'text'}`,
          first: indexes[0], last, finalParts, tools, failed, retryDiagnostics, steps: parts - tailSummary.parts + finalStart,
          duration: user?.ts != null && tail.ts != null ? Math.max(0, tail.ts - user.ts) : undefined,
          foldable: hasAnswer && !unsafe && !(running && (end === messages.length || tail.ts == null)),
        };
        for (const index of indexes) result.set(index, group);
      }
    }
    start = end;
  }
  return result;
}
