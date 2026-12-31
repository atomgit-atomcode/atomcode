import { boundedTimelineRange, speaks, timelineWeight, type TimelineMessage } from './timelineMemory.ts';
import type { ProcessView, TurnProcess } from './turnProcess.ts';
import { joinedMessages, selfStartedTurns } from './turnBoundary.ts';

/** Outer pages never cut a collapsed conversation in half. Expanded processes
 * retain a bounded inner window; only their user prompt and final answer are
 * pinned around it. Indexes still address the sole display/archive store. */
export function groupedTimelinePage(messages: readonly TimelineMessage[], size: number, start: number | null,
  budget: number, processes: ReadonlyMap<number, TurnProcess>, viewOf: (process: TurnProcess) => ProcessView,
  isCard: (toolName: string) => boolean = () => false, rows = size) {
  const range = boundedTimelineRange(messages, size, start, budget);
  // Group expansion is presentation only. Freeze/resume the original bounded
  // window so an earlier collapsed process cannot evict newer conversations.
  const windowStart = range.start, windowEnd = range.end;
  const groups: { start: number; end: number }[] = [];
  const selfStarted = selfStartedTurns(messages), joined = joinedMessages(messages);
  for (let index = 0; index < messages.length;) {
    let end = index + 1;
    while (end < messages.length && !selfStarted.has(end) && (messages[end].role !== 'user' || joined.has(end)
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
      if (process.before !== undefined) selected.add(process.before);
      // What the person said in between, user history retained by compaction and
      // independent notices are not assistant process content and must never
      // disappear into its disclosure.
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
  fillPage(messages, { range, windowStart, windowEnd, groups, selected, processIndexes }, size, rows, budget, processes, viewOf, isCard);
  return { range, windowStart, indexes: [...selected].sort((a, b) => a - b), processIndexes };
}

/** Steps that are away take room in the window and none on the page: one long
 * turn left its row alone over an empty screen, with the next turns not drawn
 * below it. Take in the turns on either side until each has enough to show. The
 * two sides do not share their room, so what arrives at the end never pushes out
 * what is being read further up. */
function fillPage(messages: readonly TimelineMessage[], page: {
  range: { start: number; end: number }; windowStart: number; windowEnd: number;
  groups: readonly { start: number; end: number }[]; selected: Set<number>; processIndexes: Set<number>;
}, size: number, rows: number, budget: number, processes: ReadonlyMap<number, TurnProcess>,
  viewOf: (process: TurnProcess) => ProcessView, isCard: (toolName: string) => boolean) {
  const { range, groups, selected, processIndexes } = page;
  const processOf = (group: { start: number; end: number }) => {
    for (let index = group.end - 1; index >= group.start; index--) if (processes.has(index)) return processes.get(index);
  };
  const draws = (index: number, process: TurnProcess | undefined) => !process || viewOf(process) === 'all'
    || (viewOf(process) === 'answer' ? messages[index].role !== 'assistant' || index === process.last || index === process.before : speaks(messages[index], isCard));
  // A side is full with `rows` rows, or with the `size` messages the window holds
  // when their steps were asked for.
  const cost = (process: TurnProcess | undefined) => process && viewOf(process) === 'all' ? rows : size;
  // What each side starts from: the window, and what was reached from it that way.
  let after = rows * size, before = rows * size;
  for (const group of groups) {
    const process = processOf(group);
    for (let index = Math.max(group.start, range.start); index < Math.min(group.end, range.end); index++) {
      if (!selected.has(index) || !draws(index, process)) continue;
      if (index >= page.windowStart) after -= cost(process);
      if (index < page.windowEnd) before -= cost(process);
    }
  }
  const fill = (direction: 1 | -1) => {
    let left = direction > 0 ? after : before, bytes = 0;
    const edge = () => direction > 0 ? range.end : range.start - 1;
    for (let at = groups.findIndex(group => group.start <= edge() && edge() < group.end);
      left > 0 && bytes <= budget && groups[at]; at += direction) {
      const group = groups[at], process = processOf(group);
      const whole = process !== undefined && viewOf(process) === 'answer';
      for (let index = edge(); index >= group.start && index < group.end; index += direction) {
        // The row of a turn is drawn with its first message here, and what ends
        // the turn with its last one.
        if (draws(index, process) || index === process?.first || index === process?.last) {
          bytes += messages[index].archiveBytes ?? timelineWeight(messages[index]);
          if (!whole && (left <= 0 || bytes > budget)) break;
          selected.add(index);
          if (!whole) processIndexes.add(index);
          left -= cost(process);
        }
        if (direction > 0) range.end = index + 1; else range.start = index;
      }
      if (range.start >= group.end || range.end <= group.start) continue;
      if (messages[group.start].role === 'user') selected.add(group.start);
      if (process?.foldable) selected.add(process.last);
    }
  };
  fill(1); fill(-1);
}
