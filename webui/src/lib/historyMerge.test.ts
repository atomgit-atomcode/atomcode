import assert from 'node:assert/strict';
import test from 'node:test';
import { historyAboveTurn } from './historyMerge.ts';

type Row = Parameters<typeof historyAboveTurn>[0][number];
const row = (role: string, text: string, more: Partial<Row> = {}): Row =>
  ({ role, parts: text ? [{ kind: 'text', text }] : [], ...more });
const texts = (rows: Row[]) => rows.map(item => item.parts.map(part => part.kind === 'text' ? part.text : '').join(''));
const old = [row('user', 'old', { ts: 1000, turnId: 1 }), row('assistant', 'answer', { ts: 2000 })];
const sent = row('user', 'go on', { ts: 100_000, turnAnchorId: 'a' });

test('what was read goes above the message sent meanwhile', () => {
  const reply = row('assistant', 'new');
  const merged = historyAboveTurn(old, [sent, reply], 'a');
  assert.deepEqual(texts(merged), ['old', 'answer', 'go on', 'new']);
  assert.equal(merged[3], reply, 'the running reply keeps its row');
  assert.deepEqual(texts(historyAboveTurn(old, [row('user', 'cached'), sent], 'a')), ['old', 'answer', 'go on'],
    'what stood above it was a copy of the history');
});

test('a read that already holds the message does not show it twice', () => {
  const partial = row('assistant', 'ne');
  const live = [sent, row('assistant', 'new')];
  const expected = ['old', 'answer', 'go on', 'new'];
  assert.deepEqual(texts(historyAboveTurn([...old, row('user', 'go on', { ts: 99_000 }), partial], live, 'a')), expected);
  assert.deepEqual(texts(historyAboveTurn([...old, row('user', 'go on'), partial], live, 'a')), expected);
  assert.deepEqual(texts(historyAboveTurn([...old, row('user', 'go on with captions', { turnId: 7 }), partial],
    [{ ...sent, turnId: 7 }, live[1]], 'a')), expected);
  assert.deepEqual(texts(historyAboveTurn([...old, row('user', 'go on [Image #1]', { ts: 100_000 })], live, 'a')), expected);
});

test('the same words said earlier stay', () => {
  const before = [row('user', 'go on', { ts: 1000 }), row('assistant', 'answer', { ts: 2000 })];
  assert.deepEqual(texts(historyAboveTurn(before, [sent], 'a')), ['go on', 'answer', 'go on']);
  assert.deepEqual(texts(historyAboveTurn([row('user', 'go on'), row('assistant', 'answer', { ts: 2000 })], [sent], 'a')),
    ['go on', 'answer', 'go on']);
  assert.deepEqual(texts(historyAboveTurn([row('user', 'go on', { turnId: 1 })], [{ ...sent, turnId: 2 }], 'a')), ['go on', 'go on']);
});

test('without the message on the page the read stands as it is', () => {
  assert.equal(historyAboveTurn(old, [], 'a'), old);
});
