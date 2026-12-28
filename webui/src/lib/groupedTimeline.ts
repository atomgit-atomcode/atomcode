import { boundedTimelineRange, speaks, type TimelineMessage } from './timelineMemory.ts';
import type { ProcessView, TurnProcess } from './turnProcess.ts';
import { selfStartedTurns } from './turnBoundary.ts';

/** Outer pages never cut a collapsed conversation in half. Expanded processes
 * retain a bounded inner window; only their user prompt and final answer are
 * pinned around it. Indexes still address the sole display/archive store. */
export function groupedTimelinePage(messages: readonly TimelineMessage[], size: number, start: number | null,
  budget: number, processes: ReadonlyMap<number, TurnProcess>, viewOf: (process: TurnProcess) => ProcessView,
  isCard: (toolName: string) => boolean = () => false) {
  const range = boundedTimelineRange(messages, size, start, budget);
  // Group expansion is presentation only. Freeze/resume the original bounded
  // window so an earlier collapsed process cannot evict newer conversations.
  const windowStart = range.start;
  const groups: { start: number; end: number }[] = [];
  const selfStarted = selfStartedTurns(messages);
  for (let index = 0; index < messages.length;) {
    let end = index + 1;
    while (end < messages.length && !selfStarted.has(end) && (messages[end].role !== 'user'
      || (messages[end] as TimelineMessage & { retainedHistory?: boolean }).retainedHistory)) end++;
    groups.push({ start: index, end }); index = end;
  }
  const selected = new Set<number>();
  const processIndexes = new Set<number>();
  for (const group of groups) {
    if (group.end <= range.start || group.start >= range.end) continue;
    // No-process/simple turns are complete too, unless exceptionally large.
    let process = processes.get(group.end - 1);
    for (let index = group.start; !process && index < group.end; index++) process = processes.get(index);
    const view = process && viewOf(process);
    if (view === 'answer' && process) {
      range.start = Math.min(range.start, group.start);
      range.end = Math.max(range.end, group.end);
      if (messages[group.start].role === 'user') selected.add(group.start);
      selected.add(process.last);
      // User history retained by compaction and independent notices are not
      // assistant process content and must never disappear into its disclosure.
      for (let index = group.start; index < group.end; index++) {
        if (messages[index].role !== 'assistant') selected.add(index);
      }
    } else {
      const from = Math.max(group.start, range.start), end = Math.min(group.end, range.end);
      for (let index = from; index < end; index++) { selected.add(index); processIndexes.add(index); }
      // Rounds of steps alone draw nothing while the steps are away. Reach past
      // them for what was said, or a long stretch of work leaves the page empty.
      if (view === 'words') {
        let room = size;
        for (let index = from; index < end; index++) if (speaks(messages[index], isCard)) room--;
        const reach = (index: number) => {
          if (!speaks(messages[index], isCard)) return;
          selected.add(index); processIndexes.add(index); room--;
        };
        for (let index = from - 1; index >= group.start && room > 0; index--) { reach(index); range.start = index; }
        for (let index = end; index < group.end && room > 0; index++) { reach(index); range.end = index + 1; }
      }
      if (messages[group.start].role === 'user') selected.add(group.start);
      if (process?.foldable) selected.add(process.last);
      // Small adjacent rows, e.g. a user prompt followed by a simple answer,
      // should not become separate pages merely at the raw window boundary.
      if (!process && group.end - group.start <= 3) {
        range.start = Math.min(range.start, group.start); range.end = Math.max(range.end, group.end);
        for (let index = group.start; index < group.end; index++) selected.add(index);
      }
    }
  }
  return { range, windowStart, indexes: [...selected].sort((a, b) => a - b), processIndexes };
}
