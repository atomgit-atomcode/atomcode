import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createBrowseRefresh, heldElsewhere, leavesRunning, sessionSelectionDisposition } from './sessionBrowse.ts';

test('an executing session can be left for history and returned to without rebinding', () => {
  assert.equal(sessionSelectionDisposition('A', 'B', true), 'browse');
  assert.equal(sessionSelectionDisposition('A', 'C', true), 'browse');
  assert.equal(sessionSelectionDisposition('A', 'A', true), 'return');
});
test('a session another runtime holds is watched, not taken', () => {
  assert.equal(sessionSelectionDisposition('A', 'B', false, true), 'browse');
  assert.equal(sessionSelectionDisposition(null, 'B', false, true), 'browse');
  assert.equal(sessionSelectionDisposition('A', 'A', false, true), 'return');
});
test('with the bound session idle, a free session opens ready to type in', () => {
  assert.equal(sessionSelectionDisposition('A', 'B', false), 'activate');
  assert.equal(sessionSelectionDisposition(null, 'B', false), 'activate');
});
test("the daemon's own runtime is not another terminal, but only a live page can join it", () => {
  assert.equal(heldElsewhere(null, false, true), false);
  assert.equal(heldElsewhere(undefined, undefined, false), false);
  assert.equal(heldElsewhere('open', false, true), true);
  assert.equal(heldElsewhere('open', true, true), false);
  assert.equal(heldElsewhere('open', true, false), true);
  assert.equal(heldElsewhere('running', true, true), false);
  assert.equal(heldElsewhere('waiting', true, true), false);
  assert.equal(heldElsewhere('running', true, false), true);
  assert.equal(heldElsewhere('waiting', false, true), true);
  // In a background slot of the terminal that follows this page.
  assert.equal(heldElsewhere('running', false, true, true), false);
});

test('a question on the terminal keeps only the terminal in place', () => {
  assert.equal(leavesRunning({ mayLeaveRunning: true, terminalAsks: true }, false), true);
  assert.equal(leavesRunning({ mayLeaveRunning: true, terminalAsks: true }, true), false);
  assert.equal(leavesRunning({ mayLeaveRunning: true, terminalAsks: false }, true), true);
  assert.equal(leavesRunning({ mayLeaveRunning: false, terminalAsks: false }, false), false);
});

test('slow refreshes do not overlap or overwrite a newer page', async () => {
  let complete!: (value: string) => void;
  let reads = 0;
  const applied: string[] = [];
  const refresh = createBrowseRefresh({
    needed: () => true, ready: () => true,
    read: () => { reads++; return new Promise<string>(resolve => { complete = resolve; }); },
    apply: value => applied.push(value),
  });
  const first = refresh.run();
  await refresh.run();
  assert.equal(reads, 1);
  complete('first'); await first;
  const second = refresh.run();
  complete('newer'); await second;
  assert.deepEqual(applied, ['first', 'newer']);
});

test('the final refresh remains owed while hidden, reading history, or after a failure', async () => {
  let owed = true;
  let ready = false;
  let fail = true;
  let reads = 0;
  const refresh = createBrowseRefresh({
    needed: () => owed, ready: () => ready,
    read: async () => { reads++; if (fail) throw new Error('offline'); return 'final'; },
    apply: () => { owed = false; },
  });
  await refresh.run(); assert.equal(reads, 0); assert.equal(owed, true);
  ready = true;
  await refresh.run(); assert.equal(owed, true);
  fail = false;
  await refresh.run(); assert.equal(owed, false);
  await refresh.run(); assert.equal(reads, 2);
});

test('navigation discards a late refresh even when the request ignores abort', async () => {
  let complete!: (value: string) => void;
  let applied = false;
  let signal!: AbortSignal;
  const refresh = createBrowseRefresh({
    needed: () => true, ready: () => true,
    read: received => { signal = received; return new Promise<string>(resolve => { complete = resolve; }); },
    apply: () => { applied = true; },
  });
  const pending = refresh.run(); refresh.stop(); complete('old'); await pending;
  assert.equal(signal.aborted, true); assert.equal(applied, false);
});

test('history opened during a refresh keeps the update pending', async () => {
  let complete!: (value: string) => void;
  let ready = true;
  let owed = true;
  const refresh = createBrowseRefresh({
    needed: () => owed, ready: () => ready,
    read: () => new Promise<string>(resolve => { complete = resolve; }),
    apply: () => { owed = false; },
  });
  const pending = refresh.run(); ready = false; complete('final'); await pending;
  assert.equal(owed, true);
  ready = true;
  const retry = refresh.run(); complete('final'); await retry;
  assert.equal(owed, false);
});
