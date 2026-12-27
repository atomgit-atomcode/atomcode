import assert from 'node:assert/strict';
import test from 'node:test';
import { selfStartedTurns } from './turnBoundary.ts';

const user = { role: 'user', ts: 1 };
const reply = (ts?: number) => ({ role: 'assistant', ts });
const starts = (...rows: Parameters<typeof selfStartedTurns>[0][number][]) => [...selfStartedTurns(rows)];

test('a reply after a finished one, with no message between, opens its own turn', () => {
  assert.deepEqual(starts(user, reply(10), reply()), [2], 'while it runs');
  assert.deepEqual(starts(user, reply(10), reply(20)), [2], 'once it ended');
  assert.deepEqual(starts(user, reply(10), { role: 'system' }, reply(20), reply(30)), [3, 4]);
});

test('the rows of one turn stay together', () => {
  assert.deepEqual(starts(user, reply(10), reply(10), user, reply(20)), []);
  assert.deepEqual(starts(user, reply(), reply()), [], 'running');
  assert.deepEqual(starts(user, reply(10), reply(), reply(), reply(10)), [], 'a long reply split for display');
  assert.deepEqual(starts(user, reply(10), reply(), reply(20)), [2], 'and split in a turn of its own');
});

test('a marked reply opens a turn even after one without a time', () => {
  const woken = { role: 'assistant', replyId: 'r', selfStarted: true };
  assert.deepEqual(starts(user, reply(), woken), [2]);
  assert.deepEqual(starts(user, reply(), woken, woken, { ...woken, ts: 9 }), [2], 'split for display');
  assert.deepEqual(starts(user, woken), [], 'nothing of an earlier turn above it');
});

test('the answer to a message that missed the turn before still belongs to it', () => {
  const waiting = { ...reply(10), parts: [] };
  assert.deepEqual(starts(user, waiting, { role: 'assistant', replyId: 'r', selfStarted: true }), []);
  assert.deepEqual(starts(user, waiting, reply(20)), []);
  assert.deepEqual(starts(user, { ...waiting, archiveKey: 'k' }, reply(20)), [2], 'an archived row had content');
});

test('history without times keeps its old grouping', () => {
  assert.deepEqual(starts(user, reply(), reply(), user, reply()), []);
  assert.deepEqual(starts(), []);
});
