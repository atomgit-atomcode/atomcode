import { test } from 'node:test';
import assert from 'node:assert/strict';
import { processSummary, turnProcesses, type ProcessMessage } from './turnProcess.ts';
import type { MsgPart } from './toolRows.ts';
const fixture = (): ProcessMessage[] => [
  { role: 'user', ts: 1000, parts: [{ kind: 'text', text: 'implement' }] },
  { role: 'assistant', parts: [{ kind: 'text', text: 'checking' }, { kind: 'tool', tool: { id: 'read', name: 'read', args: '{}', status: 'done' } }] },
  { role: 'assistant', ts: 4000, parts: [{ kind: 'text', text: 'final answer' }] },
];
test('completed process has a separate final answer and duration, without mutating history', () => {
  const messages = fixture(); const before = JSON.stringify(messages);
  const group = turnProcesses(messages).get(1)!;
  assert.equal(group.foldable, true); assert.equal(group.last, 2);
  assert.equal(group.tools, 1); assert.equal(group.duration, 3000);
  assert.deepEqual(group.finalParts, [{ kind: 'text', text: 'final answer' }]);
  assert.equal(JSON.stringify(messages), before);
});
test('active, interrupted, failed, and unresolved turns stay expanded', () => {
  assert.equal(turnProcesses(fixture(), true).get(1)!.foldable, false);
  for (const stop of ['cancelled', 'timeout', 'error']) {
    const messages = fixture(); messages[2].turnStop = stop;
    assert.equal(turnProcesses(messages).get(1)!.foldable, false);
  }
  for (const status of ['pending', 'waiting_approval', 'incomplete'] as const) {
    const messages = fixture(); const part = messages[1].parts[1];
    if (part.kind === 'tool') part.tool.status = status;
    assert.equal(turnProcesses(messages).get(1)!.foldable, false);
  }
});
test('one message can contain both process and final answer; tool-only tails never fold', () => {
  const messages = fixture(); messages[1].parts.push(...messages.pop()!.parts);
  assert.deepEqual(turnProcesses(messages).get(1)!.finalParts, [{ kind: 'text', text: 'final answer' }]);
  messages[1].parts.pop();
  assert.equal(turnProcesses(messages).get(1)!.foldable, false);
  assert.equal(turnProcesses([{ role: 'assistant', parts: [{ kind: 'text', text: 'simple answer' }] }]).size, 0);
});
test('later user input finishes the earlier group while the current one stays live', () => {
  const messages = fixture(); messages.push(...fixture());
  const groups = turnProcesses(messages, true);
  assert.equal(groups.get(1)!.foldable, true); assert.equal(groups.get(4)!.foldable, false);
});

test('reused tool ids in different turns have independent disclosure identities', () => {
  const first = fixture(); first[0].sourceSeq = 2;
  const second = fixture(); second[0].sourceSeq = 9;
  const groups = turnProcesses([...first, ...second]);
  assert.notEqual(groups.get(1)!.key, groups.get(4)!.key);
});

test('warnings and archived answer previews cannot be mistaken for a complete final answer', () => {
  const warned = fixture(); warned[2].parts.unshift({ kind: 'notice', text: 'needs attention' });
  assert.equal(turnProcesses(warned).get(1)!.foldable, false);
  const archived = fixture(); archived[2].archiveKey = 'archived-answer';
  assert.equal(turnProcesses(archived).get(1)!.foldable, false);
});

test('a connection loss keeps the partial turn expanded in both languages', () => {
  for (const prefix of ['WebUI 与 AtomCode 服务通信失败', 'WebUI communication with the AtomCode service failed']) {
    const messages = fixture();
    messages[2].parts = [{ kind: 'text', text: `partial reply\n\n[${prefix}: interrupted]` }];
    assert.equal(turnProcesses(messages).get(1)!.foldable, false);
  }
});


test('steering input does not collapse an earlier part of the running turn', () => {
  const messages = fixture();
  messages[2].ts = undefined;
  messages.push({ role: 'user', parts: [{ kind: 'text', text: 'also check this' }] });
  messages.push({ role: 'assistant', parts: [{ kind: 'text', text: 'still working' }] });
  assert.equal(turnProcesses(messages, true).get(1)!.foldable, false);
});

test('failed steps and nonzero background exits are counted even in a folded archived process', () => {
  const messages = fixture();
  messages[1].parts.push(
    { kind: 'tool', tool: { name: 'read', id: 'b', args: '{}', status: 'error' } },
    { kind: 'tool', tool: { name: 'bash_poll', id: 'c', args: '{}', status: 'done', output: 'failed\nstatus: exited (code 1)' } },
  );
  const archived = { ...messages[1], archiveKey: 'k', processSummary: processSummary(messages[1]), parts: [] };
  for (const step of [messages[1], archived]) {
    const process = turnProcesses([messages[0], step, messages[2]]).get(1)!;
    assert.equal(process.foldable, true);
    assert.equal(process.failed, 2);
    assert.equal(process.tools, 3);
  }
});

test('turn keys also isolate repeated ids when timestamps have the same precision', () => {
  const groups = turnProcesses([...fixture(), ...fixture()]);
  assert.notEqual(groups.get(1)?.key, groups.get(4)?.key);
});

test('same-clock turn keys stay stable when an earlier turn gains its first process', () => {
  const text = (value: string): MsgPart => ({ kind: 'text', text: value });
  const tool = (id: string): MsgPart => ({ kind: 'tool', tool: { id, name: 'read', args: '{}', status: 'done' } });
  const base: ProcessMessage[] = [
    { role: 'user', ts: 5000, parts: [text('one')] },
    { role: 'assistant', ts: 5000, parts: [text('answer one')] },
    { role: 'user', ts: 5000, parts: [text('two')] },
    { role: 'assistant', ts: 5000, parts: [text('check'), tool('t'), text('answer two')] },
  ];
  const before = turnProcesses(base).get(3)!;
  const grown = base.map((message, index) => index === 1
    ? { ...message, parts: [text('check'), tool('u'), text('answer one')] }
    : message);
  assert.equal(turnProcesses(grown).get(3)!.key, before.key);
});

test('an archived summary from an older build without failures does not become NaN', () => {
  const messages = fixture();
  const archived = {
    ...messages[1], archiveKey: 'old', parts: [],
    processSummary: { tools: 1, firstTool: 'read', unsafe: false, finalStart: 2, parts: 2, hasAnswer: false } as unknown as ReturnType<typeof processSummary>,
  };
  const process = turnProcesses([messages[0], archived, messages[2]]).get(1)!;
  assert.equal(process.failed, 0);
  assert.equal(process.tools, 1);
});

test('error examples in plain text, Markdown and code do not change the answer or hide steps', () => {
  for (const text of ['Example: [Error: missing]', '**[错误: 示例]**', '`[Connection error: example]`']) {
    const messages = fixture();
    messages[2].parts = [{ kind: 'text', text }];
    const process = turnProcesses(messages).get(1)!;
    assert.equal(process.foldable, true);
    assert.deepEqual(process.finalParts, messages[2].parts);
    assert.equal(process.tools, 1);
    assert.equal(process.failed, 0);
  }
});

test('an actual diagnostic keeps partial content and tools expanded even if more text follows', () => {
  const messages = fixture();
  messages[2].parts.push({ kind: 'notice', text: 'lost', tone: 'error' }, { kind: 'text', text: '**partial**' });
  const process = turnProcesses(messages).get(1)!;
  assert.equal(process.foldable, false);
  assert.equal(process.tools, 1);
  assert.equal(messages[2].parts.length, 3);
});

test('retry details collect across assistant rounds but stop at the next turn', () => {
  const messages = [...fixture(), ...fixture()];
  messages[1].retryDiagnostics = ['first', 'second'];
  messages[2].retryDiagnostics = ['third'];
  messages[4].retryDiagnostics = ['current'];
  const processes = turnProcesses(messages, true);
  assert.deepEqual(processes.get(2)?.retryDiagnostics, ['first', 'second', 'third']);
  assert.deepEqual(processes.get(5)?.retryDiagnostics, ['current']);
  assert.deepEqual(messages[1].retryDiagnostics, ['first', 'second']);
});
test('a turn that started by itself neither folds the answer before it nor counts from its message', () => {
  const step = (id: string): MsgPart => ({ kind: 'tool', tool: { id, name: 'bash', args: '{}', status: 'done' } });
  const answer = (text: string): MsgPart => ({ kind: 'text', text });
  const asked: ProcessMessage[] = [
    { role: 'user', ts: 1000, turnAnchorId: 'mine', parts: [answer('build in the background')] },
    { role: 'assistant', replyId: 'r1', ts: 4000, parts: [step('a'), answer('started, here is the full answer')] },
  ];
  const woken: ProcessMessage = { role: 'assistant', replyId: 'r2', parts: [step('b'), answer('the build passed')] };
  const running = turnProcesses([...asked, woken], true);
  assert.equal(running.get(1)!.last, 1);
  assert.equal(running.get(1)!.foldable, true, 'its steps fold, its answer stays');
  assert.deepEqual(running.get(1)!.finalParts, [answer('started, here is the full answer')]);
  assert.equal(running.get(1)!.duration, 3000);
  assert.equal(running.get(2)!.foldable, false);
  const done = turnProcesses([...asked, { ...woken, ts: 99_000, turnDuration: 5000 }]);
  assert.equal(done.get(2)!.duration, 5000);
  assert.equal(done.get(2)!.key, running.get(2)!.key, 'what the reader opened stays open when it ends');
  assert.notEqual(done.get(1)!.key, done.get(2)!.key);
  const stored = turnProcesses([...asked, { ...woken, replyId: undefined, ts: 99_000 }]);
  assert.equal(stored.get(2)!.duration, undefined, 'no start is known: no time is claimed');
});
test('turns without any clock keep their keys when earlier pages arrive', () => {
  const turn = (id: string, ts?: number): ProcessMessage[] => [
    { role: 'user', parts: [{ kind: 'text', text: 'go' }] },
    { role: 'assistant', parts: [{ kind: 'tool', tool: { id, name: 'bash', args: '{}', status: 'done' } }] },
    { role: 'assistant', ts, parts: [{ kind: 'text', text: 'done' }] },
  ];
  for (const ts of [undefined, 9000]) {
    const key = turnProcesses(turn('recent', ts)).get(1)!.key;
    const longer = turnProcesses([...turn('older'), ...turn('recent', ts)]);
    assert.equal(longer.get(4)!.key, key);
    assert.notEqual(longer.get(1)!.key, key);
  }
  const reused = turnProcesses([...turn('call_0'), ...turn('call_0')]);
  assert.notEqual(reused.get(1)!.key, reused.get(4)!.key, 'even when call ids repeat');
});
