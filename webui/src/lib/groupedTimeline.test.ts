import { test } from 'node:test';
import assert from 'node:assert/strict';
import { groupedTimelinePage } from './groupedTimeline.ts';
import { processSummary, processView, turnProcesses, type ProcessMessage, type TurnProcess } from './turnProcess.ts';

const folded = (process: TurnProcess) => processView(process, false);
import { archivedMessage, segmentMessages } from './timelineMemory.ts';

const fixture = () => segmentMessages<ProcessMessage>([
  { role: 'user', ts: 1, parts: [{ kind: 'text', text: 'request' }] },
  { role: 'assistant', ts: 2, parts: [...Array.from({ length: 1000 }, (_, index) => ({ kind: 'tool' as const,
    tool: { id: String(index), name: 'read', args: '{}', status: 'done' as const } })), { kind: 'text', text: 'complete final answer' }] },
]);

test('a huge completed turn loads as one collapsed group at either raw page boundary', () => {
  const messages = fixture(), processes = turnProcesses(messages);
  for (const start of [null, 0, 40]) {
    const page = groupedTimelinePage(messages, 12, start, 1024 * 1024, processes, folded);
    assert.deepEqual(page.range, { start: 0, end: messages.length });
    assert.deepEqual(page.indexes, [0, messages.length - 1]);
  }
});
test('archive metadata keeps a completed group foldable without hydrating its process', () => {
  const messages = fixture().map((message, index) => ({ ...archivedMessage(message, String(index)), processSummary: processSummary(message) }));
  const processes = turnProcesses(messages);
  assert.equal(processes.get(1)!.foldable, true);
  assert.equal(processes.get(1)!.tools, 1000);
  assert.deepEqual(processes.get(1)!.finalParts, [], 'preview text is never rendered as a final answer');
  assert.deepEqual(groupedTimelinePage(messages, 12, 40, 1024 * 1024, processes, folded).indexes, [0, messages.length - 1]);
});
test('expanded huge processes remain bounded, pin the prompt and answer, and page forward', () => {
  const messages = fixture(), processes = turnProcesses(messages);
  const page = groupedTimelinePage(messages, 12, 40, 1024 * 1024, processes, () => 'all');
  assert.deepEqual(page.range, { start: 40, end: 52 });
  assert.equal(page.indexes.length, 14);
  assert.equal(page.indexes[0], 0);
  assert.equal(page.indexes[13], messages.length - 1);
  assert.equal(page.processIndexes.has(messages.length - 1), false);
});
test('a long stretch of steps does not push what was said off the page', () => {
  for (const size of [12, 32]) {
    const step = (id: number) => ({ role: 'assistant' as const, parts: [{ kind: 'tool' as const,
      tool: { id: `s${id}`, name: 'read', args: '{}', status: 'done' as const } }] });
    const said = (text: string) => ({ role: 'assistant' as const, parts: [{ kind: 'text' as const, text }] });
    const messages: ProcessMessage[] = [{ role: 'user', ts: 1, parts: [{ kind: 'text', text: 'request' }] },
      said('first'), step(0), said('second'), ...Array.from({ length: 60 }, (_, index) => step(index + 1))];
    const processes = turnProcesses(messages, true);
    const live = groupedTimelinePage(messages, size, null, 1024 * 1024, processes, folded);
    assert.ok([0, 1, 3].every(index => live.indexes.includes(index)), `${size}: ${live.indexes}`);
    assert.deepEqual(live.range, { start: 0, end: messages.length });
    // Leaving the bottom keeps the same page, and what is said next joins it.
    const more = [...messages, said('third')];
    const frozen = groupedTimelinePage(more, size, live.windowStart, 1024 * 1024, turnProcesses(more, true), folded);
    assert.deepEqual(frozen.indexes, [...live.indexes, more.length - 1]);
    // With the steps asked for, the window is of steps again.
    assert.equal(groupedTimelinePage(messages, size, null, 1024 * 1024, processes, () => 'all').indexes.includes(3), false);
  }
});
test('a plugin card and a step waiting for the person are reached like words, archived or not', () => {
  const step = (id: number, name = 'read', status: 'done' | 'waiting_approval' = 'done'): ProcessMessage =>
    ({ role: 'assistant', parts: [{ kind: 'tool', tool: { id: `s${id}`, name, args: '{}', status } }] });
  const messages: ProcessMessage[] = [{ role: 'user', ts: 1, parts: [{ kind: 'text', text: 'request' }] },
    step(0, 'chart'), step(1), step(2, 'bash', 'waiting_approval'), ...Array.from({ length: 60 }, (_, index) => step(index + 3))];
  const archived = messages.map((message, index) => index === 1
    ? { ...archivedMessage(message, String(index)), processSummary: processSummary(message) } : message);
  for (const list of [messages, archived]) {
    const page = groupedTimelinePage(list, 12, null, 1024 * 1024, turnProcesses(list, true), folded, name => name === 'chart');
    assert.deepEqual(page.indexes.slice(0, 3), [0, 1, 3]);
  }
});
test('reaching for what was said is bounded', () => {
  const messages: ProcessMessage[] = [{ role: 'user', ts: 1, parts: [{ kind: 'text', text: 'request' }] },
    ...Array.from({ length: 200 }, (_, index) => ({ role: 'assistant' as const, parts: index % 5
      ? [{ kind: 'tool' as const, tool: { id: String(index), name: 'read', args: '{}', status: 'done' as const } }]
      : [{ kind: 'text' as const, text: `said ${index}` }] }))];
  const page = groupedTimelinePage(messages, 12, null, 1024 * 1024, turnProcesses(messages, true), folded);
  assert.equal(page.indexes.filter(index => messages[index].parts[0].kind === 'text').length, 12 + 1, 'twelve and the question');
  assert.ok(page.range.start > 0 && page.windowStart > page.range.start);
});
test('active or failed processes are not hidden, and simple user-answer pairs stay together', () => {
  const messages = fixture();
  const page = groupedTimelinePage(messages, 12, null, 1024 * 1024, turnProcesses(messages, true), folded);
  assert.ok(page.indexes.length > 2);
  const simple: ProcessMessage[] = [{ role: 'user', parts: [] }, { role: 'assistant', parts: [{ kind: 'text', text: 'answer' }] }];
  assert.deepEqual(groupedTimelinePage(simple, 1, null, 1024, turnProcesses(simple), folded).indexes, [0, 1]);
});


test('retained user history and system notices stay visible inside a completed group', () => {
  const messages = fixture();
  messages.splice(2, 0, { role: 'user', retainedHistory: true, parts: [{ kind: 'text', text: 'retained specification' }] },
    { role: 'system', parts: [{ kind: 'notice', text: 'important notice' }] });
  const page = groupedTimelinePage(messages, 12, null, 1024 * 1024, turnProcesses(messages), folded);
  assert.deepEqual(page.indexes, [0, 2, 3, messages.length - 1]);
});


test('leaving the bottom freezes the bounded window without dropping recent conversations', () => {
  for (const size of [12, 32]) for (const budget of [4096, 3 * 1024 * 1024]) {
    const messages: ProcessMessage[] = [...fixture(), ...Array.from({ length: 4 }, (_, index) => [
      { role: 'user' as const, parts: [{ kind: 'text' as const, text: `recent ${index}` }] },
      { role: 'assistant' as const, parts: [{ kind: 'text' as const, text: `answer ${index}` }] },
    ]).flat()];
    const processes = turnProcesses(messages);
    const latest = groupedTimelinePage(messages, size, null, budget, processes, folded);
    assert.ok(latest.windowStart > latest.range.start, 'the collapsed group extends before the raw window');
    const frozen = groupedTimelinePage(messages, size, latest.windowStart, budget, processes, folded);
    assert.deepEqual(frozen.indexes, latest.indexes);
    assert.deepEqual(frozen.range, latest.range);
    assert.deepEqual(frozen.processIndexes, latest.processIndexes);
    // Server history prepends shift indexes; they must not replace the current window either.
    const older: ProcessMessage[] = [{ role: 'user', parts: [] }, { role: 'assistant', parts: [] }];
    const prepended = [...older, ...messages];
    const shifted = groupedTimelinePage(prepended, size, latest.windowStart + older.length, budget, turnProcesses(prepended), folded);
    assert.deepEqual(shifted.indexes, latest.indexes.map(index => index + older.length));
  }
});
