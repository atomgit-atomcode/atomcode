import test from 'node:test';
import assert from 'node:assert/strict';
import { commandCompactNotices, liveCompactNotices } from './compactNotices.ts';

const t = (key: string, vars?: Record<string, string | number>) => vars ? `${key} ${JSON.stringify(vars)}` : key;

test('a live compaction someone asked for always says how it ended', () => {
  assert.deepEqual(liveCompactNotices({ result: { kind: 'nothing' } }, t), ['cmd.compact.none']);
  assert.deepEqual(liveCompactNotices({ result: { kind: 'interrupted' } }, t), ['cmd.compact.interrupted']);
  assert.deepEqual(liveCompactNotices({ result: { kind: 'done', removed: 0, before: 90, after: 20 } }, t),
    ['cmd.compact.shortened {"before":90,"after":20}']);
  assert.deepEqual(liveCompactNotices({ result: { kind: 'done', removed: 3, before: 90, after: 20 } }, t),
    ['cmd.compact.done {"n":3,"before":90,"after":20}']);
  assert.deepEqual(liveCompactNotices({ stopped: true }, t), ['cmd.compact.stopped']);
  assert.deepEqual(liveCompactNotices({ diagnostic: 'summary failed' }, t), ['summary failed']);
});

test('an automatic compaction that carries no result says nothing', () => {
  assert.deepEqual(liveCompactNotices({}, t), []);
});

test('a stored session is told when another model wrote its summary', () => {
  const ran = { kind: 'compact' as const, applied: true, removed_messages: 4, before_tokens: 90, after_tokens: 20 };
  assert.deepEqual(commandCompactNotices(ran, t), ['cmd.compact.done {"n":4,"before":90,"after":20}']);
  assert.deepEqual(commandCompactNotices({ ...ran, notice: 'replaced' }, t),
    ['replaced', 'cmd.compact.done {"n":4,"before":90,"after":20}']);
  assert.deepEqual(commandCompactNotices({ ...ran, applied: false, stopped: true }, t), ['cmd.compact.stopped']);
  assert.deepEqual(commandCompactNotices({ ...ran, applied: false }, t), ['cmd.compact.none']);
});
