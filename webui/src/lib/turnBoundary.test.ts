import assert from 'node:assert/strict';
import test from 'node:test';
import { joinedMessages, selfStartedTurns } from './turnBoundary.ts';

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

const joins = (...rows: Parameters<typeof joinedMessages>[0][number][]) => [...joinedMessages(rows)];

test('a message sent into a running turn belongs to it', () => {
  const sent = (turnId?: number, joinsTurn?: boolean) => ({ role: 'user', turnId, joinsTurn });
  assert.deepEqual(joins(sent(1), reply(5), sent(1), sent(1), reply(9), sent(2), reply(12)), [2, 3], 'history: by the ID of the turn');
  assert.deepEqual(joins(user, reply(5), user, reply(9)), [], 'nothing says so');
  assert.deepEqual(joins(sent(4, false), reply(), sent(undefined, true), reply()), [2], 'live: as it was seen');
  // A new runtime counts its turns from 1 again.
  assert.deepEqual(joins(sent(1), reply(5), sent(1, false), reply()), []);
  assert.deepEqual(joins(sent(1), reply(5), { ...sent(1), retainedHistory: true }), [], 'kept by a compaction');
  assert.deepEqual(joins({ role: 'system' }, sent(undefined, true), reply()), [], 'there is no turn to join');
});

test('a message that came too late for the turn opens the next one', () => {
  const late = { role: 'user', joinsTurn: true }, empty = { role: 'assistant', parts: [], replyId: 'a' };
  const next = { role: 'assistant', parts: ['words'], replyId: 'b', selfStarted: true };
  const done = { role: 'assistant', parts: ['words'], ts: 9 };
  assert.deepEqual(joins(user, done, late, empty, next), []);
  assert.deepEqual(joins(user, done, late, empty, late, empty, next), [4], 'two of them share that turn');
  assert.deepEqual(joins(user, done, late, { ...done, replyId: 'a' }, next), [2], 'one that was answered did join');
  assert.deepEqual(joins(user, done, next, late, empty), [3], 'and so does one sent into a turn nobody opened');
});
