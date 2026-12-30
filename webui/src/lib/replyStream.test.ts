import { test } from 'node:test';
import assert from 'node:assert/strict';
import { appendReplyText, ReplyStream, replyNotice, withoutPendingInputs, withoutSend } from './replyStream.ts';
import { createLiveLifecycleState, reduceLiveLifecycle } from './chatTerminal.ts';
import { segmentMessages, type TimelineMessage } from './timelineMemory.ts';
import { turnProcesses } from './turnProcess.ts';

function fixture() {
  let generation: number | AbortSignal = 1;
  let messages: (TimelineMessage & { replyId?: string })[] = [];
  const jobs = new Set<() => void>();
  const commits: string[] = [];
  const stream = new ReplyStream(() => generation, (id, text) => {
    commits.push(text);
    messages = appendReplyText(messages, id, text);
  }, {
    set(callback, ms) {
      assert.equal(ms, 50);
      const fire = () => { jobs.delete(fire); callback(); };
      jobs.add(fire);
      return fire;
    },
    clear(callback) { jobs.delete(callback as () => void); },
  });
  function start(id: string) {
    const reply = stream.start(id);
    messages.push({ role: 'user', parts: [] }, { role: 'assistant', replyId: id, parts: [] });
    return reply;
  }
  function diagnostic(reason: string, tone: 'error' | 'warning' = 'error') {
    stream.flush();
    const update = replyNotice(stream.current, { kind: 'notice', text: tone + ': ' + reason, tone, reason });
    if (update) messages = update(messages);
  }
  return { stream, start, diagnostic, jobs, commits,
    setGeneration(value: number | AbortSignal) { generation = value; },
    get messages() { return messages; },
    replace(value: typeof messages) { messages = value; },
  };
}

test('/chat commits pending Markdown before a disconnect and keeps tools and partial output open', () => {
  const f = fixture();
  const request = f.start('req');
  f.messages[1].parts.push({ kind: 'tool', tool: { name: 'bash', id: 'run', args: '{}', status: 'done' } });
  f.stream.push('**part'); f.stream.push('ial**');
  assert.equal(f.jobs.size, 1);
  f.diagnostic('connection lost');
  f.stream.finish(request);
  assert.deepEqual(f.commits, ['**partial**']);
  assert.deepEqual(f.messages[1].parts.map(p => p.kind), ['tool', 'text', 'notice']);
  assert.equal(turnProcesses(f.messages).get(1)?.foldable, false);
  assert.equal(f.jobs.size, 0);
});

test('/live diagnostic is not a terminal, and the matching abnormal idle state does not duplicate it', () => {
  const f = fixture();
  f.setGeneration(new AbortController().signal);
  f.start('echo');
  let state = reduceLiveLifecycle(createLiveLifecycleState(), { type: 'input_accepted' }).state;
  f.stream.push('before');
  for (const message of ['failure', 'failure']) {
    const step = reduceLiveLifecycle(state, { type: 'error', message });
    state = step.state;
    assert.equal(state.running, true);
    assert.equal(step.terminal, undefined);
    f.diagnostic(step.diagnostic!);
  }
  f.stream.push('after');
  const idle = reduceLiveLifecycle(state, { type: 'state', running: false, stopReason: 'internal_error', message: 'failure' });
  assert.ok(idle.terminal?.discardQueued);
  f.diagnostic(idle.terminal.detail, 'warning');
  f.stream.finish();
  assert.deepEqual(f.messages[1].parts, [
    { kind: 'text', text: 'before' },
    { kind: 'notice', text: 'error: failure', tone: 'error', reason: 'failure' },
    { kind: 'text', text: 'after' },
  ]);
  f.start('next'); f.diagnostic('failure');
  assert.equal(f.messages[3].parts.length, 1, 'a later turn can report the same cause');
});

test('starting another assistant or reaching idle drains the prior tail, even before the timer fires', () => {
  const f = fixture();
  const old = f.start('old');
  f.stream.push('first');
  const [lateTimer] = f.jobs;
  const next = f.start('new');
  f.stream.push('second');
  lateTimer();
  f.stream.finish(old);
  assert.equal(f.stream.current, next);
  assert.deepEqual(f.commits, ['first']);
  assert.equal(f.jobs.size, 1);
  f.stream.finish();
  assert.deepEqual(f.messages[1].parts, [{ kind: 'text', text: 'first' }]);
  assert.deepEqual(f.messages[3].parts, [{ kind: 'text', text: 'second' }]);
  assert.equal(f.jobs.size, 0);
});

test('switch A → B → A, a replaced live reader and an unmount cannot emit a stale fragment', () => {
  for (const generation of [3, new AbortController().signal]) {
    const f = fixture();
    const old = f.start('same-id');
    f.stream.push('stale');
    const [late] = f.jobs;
    f.setGeneration(generation);
    late();
    f.stream.discard();
    f.start('same-id');
    f.stream.push('own');
    f.stream.finish(old);
    f.stream.flush();
    assert.deepEqual(f.commits, ['own']);
    f.stream.push('unmounted');
    const [stale] = f.jobs;
    f.stream.discard();
    stale();
    assert.deepEqual(f.commits, ['own']);
    assert.equal(f.jobs.size, 0);
  }
});

test('a snapshot replaces the target even in the same session, without merging text into its tail', () => {
  const f = fixture();
  f.start('before'); f.stream.push('do not duplicate');
  const [late] = f.jobs;
  const snapshot = [{ role: 'assistant' as const, parts: [{ kind: 'text' as const, text: 'snapshot' }] }];
  assert.equal(appendReplyText(snapshot, 'before', 'stale'), snapshot);
  f.stream.discard(); f.replace(snapshot);
  late();
  assert.equal(f.messages, snapshot);
  assert.deepEqual(f.commits, []);
});

test('recovering a pending input preserves its live tail and cannot delete already received output', () => {
  const f = fixture();
  f.start('original');
  f.stream.push('before');
  f.start('pending');
  f.messages[2].pendingSteerId = f.messages[3].pendingSteerId = 'pending';
  const pending = new Set(['pending']);
  const optimistic = f.messages.slice();
  assert.equal(withoutPendingInputs(optimistic, pending).length, 2, 'empty rejected placeholder is removed');
  f.stream.push('in flight');
  f.replace(withoutPendingInputs(f.messages, pending, f.stream.current?.id));
  f.diagnostic('interrupted');
  assert.equal(f.messages.length, 3);
  assert.equal(f.messages[2].pendingSteerId, undefined);
  assert.deepEqual(f.messages[2].parts.map(p => p.kind), ['text', 'notice']);
  assert.deepEqual(f.commits, ['before', 'in flight']);
  const ended = withoutPendingInputs([{ ...f.messages[2], pendingSteerId: 'pending' }], pending);
  assert.deepEqual(ended, [f.messages[2]], 'a late rollback preserves text and notices');
});

test('out-of-turn errors are independent session notices, deduplicated even without an assistant', () => {
  for (const role of [undefined, 'user', 'assistant'] as const) {
    const f = fixture();
    if (role) f.messages.push({ role, ts: 30, parts: [{ kind: 'text', text: 'finished' }] });
    const before = structuredClone(f.messages);
    f.diagnostic('idle'); f.diagnostic('idle'); f.diagnostic('idle', 'warning');
    assert.deepEqual(f.messages.slice(0, -1), before);
    assert.equal(f.messages.at(-1)?.role, 'system');
    assert.deepEqual(f.messages.at(-1)?.parts, [{ kind: 'notice', text: 'error: idle', tone: 'error', reason: 'idle' }]);
  }
});

test('a repeated diagnostic remains deduplicated across segments and different causes remain visible', () => {
  const f = fixture();
  f.start('a'); f.diagnostic('one');
  for (let i = 0; i < 20; i++) f.messages[1].parts.push({ kind: 'text', text: String(i) });
  f.replace(segmentMessages(f.messages));
  f.diagnostic('two'); f.diagnostic('one');
  const notices = f.messages.flatMap(m => m.parts).filter(p => p.kind === 'notice');
  assert.deepEqual(notices.map(p => p.reason), ['one', 'two']);
});

test('a local error without a wire reason is deduplicated by its displayed text within one reply', () => {
  const f = fixture();
  const first = f.start('first');
  const local = { kind: 'notice', tone: 'error', text: 'could not cancel' } as const;
  const apply = replyNotice(first, local);
  assert.ok(apply);
  f.replace(apply(f.messages));
  f.stream.push('more');
  assert.equal(replyNotice(first, local), undefined);
  const second = f.start('second');
  f.stream.finish(first);
  assert.ok(replyNotice(second, local));
  assert.equal(f.stream.current, second);
});

test('a terminal error without a wire reason replaces the warning with the same displayed cause', () => {
  const f = fixture();
  f.start('reply');
  const warning = { kind: 'notice' as const, tone: 'warning' as const, text: 'same cause' };
  const error = { kind: 'notice' as const, tone: 'error' as const, text: 'same cause' };
  const first = replyNotice(f.stream.current, warning);
  assert.ok(first);
  f.replace(first(f.messages));
  const second = replyNotice(f.stream.current, error);
  assert.ok(second);
  f.replace(second(f.messages));
  assert.deepEqual(f.messages[1].parts, [error]);
  assert.equal(replyNotice(f.stream.current, error), undefined);
});

test('a deduplicated system notice does not consume the reply error cause', () => {
  const f = fixture();
  const reply = f.stream.start('reply');
  const notice = { kind: 'notice' as const, tone: 'error' as const, text: 'same failure', reason: 'core' };
  const existing = { role: 'system' as const, parts: [notice], ts: 1 };
  f.replace([existing]);
  const first = replyNotice(reply, notice);
  assert.ok(first);
  assert.equal(first(f.messages), f.messages, 'duplicate trailing system notice is not appended');
  f.replace([{ role: 'assistant', replyId: reply.id, parts: [] }]);
  const second = replyNotice(reply, notice);
  assert.ok(second, 'dedupe without commit did not consume the cause');
  const next = second([{ role: 'assistant', replyId: reply.id, parts: [] }]);
  assert.deepEqual(next, [{ role: 'assistant', replyId: reply.id, parts: [notice] }]);
  assert.equal(replyNotice(reply, notice), undefined);
});

test('a message the model never had leaves with its empty reply, and nothing else does', () => {
  const user = (text: string, key: object) => ({ role: 'user' as const, parts: [{ kind: 'text' as const, text }], ...key });
  const said = [{ kind: 'text' as const, text: 'a warning' }];
  for (const key of ['pendingSteerId', 'chatRequestId']) {
    const before = [user('kept', { [key]: 'old' }), { role: 'assistant' as const, parts: said, [key]: 'old' }];
    const sent = [user('gone', { [key]: 'new' }), { role: 'assistant' as const, parts: [], replyId: 'new', [key]: 'new' }];
    assert.deepEqual(withoutSend([...before, ...sent], 'new'), before);
    const warned = { ...sent[1], parts: said };
    assert.deepEqual(withoutSend([...before, sent[0], warned], 'new'), [...before, warned]);
    assert.equal(withoutSend([...before, ...sent], 'another').length, 4);
  }
});
