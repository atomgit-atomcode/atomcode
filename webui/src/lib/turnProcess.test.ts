import { test } from 'node:test';
import assert from 'node:assert/strict';
import { hasProcessRow, lastWords, processSummary, processView, turnProcesses, type ProcessMessage } from './turnProcess.ts';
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
test('active, interrupted, failed, and unresolved turns keep what was said', () => {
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
test('steps leave the page while a turn runs and after it stopped, and the answer alone stays once it is there', () => {
  const live = turnProcesses(fixture(), true).get(1)!;
  assert.equal(live.running, true); assert.equal(live.startedAt, 1000);
  assert.equal(processView(live, false), 'words');
  assert.equal(processView(live, true), 'all');
  const done = turnProcesses(fixture()).get(1)!;
  assert.equal(done.running, false);
  assert.equal(processView(done, false), 'answer');
  assert.equal(processView(done, 'words'), 'words', 'a turn that ended while it was being read keeps its words');
  const messages = fixture(); messages[2].turnStop = 'cancelled';
  const stopped = turnProcesses(messages).get(1)!;
  assert.equal(stopped.stopped, true);
  assert.equal(processView(stopped, false), 'words');
  assert.equal(hasProcessRow(stopped), true);
  messages[1].parts.pop();
  assert.equal(hasProcessRow(turnProcesses(messages).get(1)!), false, 'nothing was done, so there is nothing to open');
});
test('a plan and a look at a running job are not steps', () => {
  const messages = fixture();
  messages[1].parts.push({ kind: 'tool', tool: { id: 'b', name: 'todowrite', args: '{}', status: 'done' } },
    { kind: 'tool', tool: { id: 'c', name: 'bash_poll', args: '{}', status: 'done', output: 'status: running' } });
  assert.equal(turnProcesses(messages).get(1)!.tools, 1);
});
test('the count does not go up and down with every look at a job, and the row stays', () => {
  const poll = (status: 'pending' | 'done' | 'error' | 'incomplete', output?: string): MsgPart =>
    ({ kind: 'tool', tool: { id: 'p', name: 'bash_poll', args: '{}', status, output } });
  const turn = (last: MsgPart, turnStop?: string): ProcessMessage[] => [...fixture().slice(0, 2), { role: 'assistant', turnStop, parts: [last] }];
  const looking = turnProcesses(turn(poll('pending')), true).get(1)!;
  assert.equal(looking.tools, 1);
  assert.equal(turnProcesses(turn(poll('done', 'status: running')), true).get(1)!.tools, 1);
  assert.equal(turnProcesses(turn(poll('incomplete'), 'cancelled')).get(1)!.tools, 1);
  const failed = turnProcesses(turn(poll('error')), true).get(1)!;
  assert.deepEqual([failed.tools, failed.failed], [2, 1], 'one that failed is a step');
  // With nothing else done, there is still something behind the row.
  for (const last of [poll('pending'), poll('done', 'status: running')]) {
    const only = turnProcesses([fixture()[0], { role: 'assistant', parts: [last] }], true).get(1)!;
    assert.equal(only.tools, 0);
    assert.equal(hasProcessRow(only), true);
    assert.equal(processView(only, false), 'words');
  }
});
test('a turn knows whether anything was said in it, wherever that was', () => {
  const step: MsgPart = { kind: 'tool', tool: { id: 'x', name: 'bash', args: '{}', status: 'incomplete' } };
  assert.equal(turnProcesses([...fixture().slice(0, 2), { role: 'assistant', parts: [step] }]).get(2)!.said, true);
  assert.equal(turnProcesses([fixture()[0], { role: 'assistant', parts: [step] }]).get(1)!.said, false);
});
test('a step cut short by stopping the turn did not fail', () => {
  const messages = fixture().slice(0, 2);
  messages[1].turnStop = 'cancelled';
  messages[1].parts.push({ kind: 'tool', tool: { id: 'b', name: 'bash', args: '{}', status: 'incomplete' } },
    { kind: 'tool', tool: { id: 'c', name: 'bash', args: '{}', status: 'error' } });
  assert.equal(turnProcesses(messages).get(1)!.failed, 1);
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
test('a turn of which only the end was kept is not said to have taken no time', () => {
  const step: MsgPart = { kind: 'tool', tool: { id: 'a', name: 'bash', args: '{}', status: 'done' } };
  const of = (asked: number, done: number) => turnProcesses([
    { role: 'user', ts: asked, parts: [{ kind: 'text', text: 'build' }] },
    { role: 'assistant', ts: done, parts: [step, { kind: 'text', text: 'built' }] },
  ]).get(1)!.duration;
  assert.equal(of(4000, 4000), undefined);
  assert.equal(of(4000, 3000), undefined);
  assert.equal(of(4000, 4001), 1);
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

test('messages sent into a running turn leave it one process with one time', () => {
  const step = (id: string, ts?: number, text = ''): ProcessMessage => ({ role: 'assistant', ts, parts: [
    ...(text ? [{ kind: 'text' as const, text }] : []), { kind: 'tool', tool: { id, name: 'read', args: '{}', status: 'done' } }] });
  const user = (ts: number, turnId?: number, joinsTurn?: boolean): ProcessMessage => ({ role: 'user', ts, turnId, joinsTurn, parts: [{ kind: 'text', text: 'ask' }] });
  const answer: ProcessMessage = { role: 'assistant', ts: 100_000, parts: [{ kind: 'text', text: 'answer' }] };
  for (const [name, second, third] of [
    ['in history', user(61_000, 7), user(91_000, 7)],
    ['kept with one time for the turn', user(1000, 7), user(1000, 7)],
    ['seen live', user(61_000, undefined, true), user(91_000, undefined, true)],
  ] as const) {
    const messages = [user(1000, 7), step('a', undefined, 'looking'), step('b'), second, step('c', undefined, 'still at it'), third, step('d'), answer, user(200_000, 8), step('e', 203_000)];
    const processes = turnProcesses(messages), turn = processes.get(1)!;
    assert.equal(new Set(processes.values()).size, 2, name);
    assert.deepEqual([...processes].filter(([, process]) => process === turn).map(([index]) => index).sort((a, b) => a - b), [1, 2, 3, 4, 5, 6, 7], name);
    assert.equal(turn.duration, 99_000, name);
    assert.equal(turn.tools, 4, name);
    assert.equal(turn.foldable, true, name);
    // What they spoke to stays; what was said between their messages is behind the row.
    assert.equal(turn.before, 1, name);
    assert.deepEqual([turn.first, turn.last], [1, 7], name);
  }
  assert.equal(turnProcesses([user(1000, 7), step('a'), user(2000, 7), step('b'), answer]).get(1)!.before, undefined, 'nothing was said');
  const early = turnProcesses([user(1000, 7), user(2000, 7), step('a'), answer]).get(2)!;
  assert.deepEqual([early.first, early.before], [1, undefined], 'spoken before any work');
  assert.equal(turnProcesses([user(1000, 7), step('a'), user(2000, 7), step('b')], true).get(1)!.running, true);
  assert.deepEqual(lastWords([{ kind: 'text', text: 'one' }, { kind: 'text', text: 'two' }, { kind: 'text', text: ' ' }]), [{ kind: 'text', text: 'two' }]);
});
