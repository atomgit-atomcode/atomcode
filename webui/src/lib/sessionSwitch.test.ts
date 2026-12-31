import test from 'node:test';
import assert from 'node:assert/strict';
import { loadAfterSessionSwitch, readHistoryPage } from './sessionSwitch.ts';

test('history is fetched only after the shared session switch is accepted', async () => {
  let accept!: (value: boolean) => void;
  const accepted = new Promise<boolean>(resolve => { accept = resolve; });
  let loads = 0;
  const result = loadAfterSessionSwitch(accepted, () => true, async () => ++loads);
  await Promise.resolve();
  assert.equal(loads, 0);
  accept(true);
  assert.equal(await result, 1);
});

test('a rejected or superseded switch never loads its history', async () => {
  let loads = 0;
  assert.equal(await loadAfterSessionSwitch(Promise.resolve(false), () => true, async () => ++loads), undefined);
  let accept!: (value: boolean) => void;
  const accepted = new Promise<boolean>(resolve => { accept = resolve; });
  let generation = 1;
  const result = loadAfterSessionSwitch(accepted, () => generation === 1, async () => ++loads);
  generation = 3;
  accept(true);
  assert.equal(await result, undefined);
  assert.equal(loads, 0);
  assert.equal(await loadAfterSessionSwitch(undefined, () => true, async () => ++loads), 1);
});

test('a confirmed blank page, an unreadable conversation and a stale cache are distinct', async () => {
  const unavailable = async () => { throw new Error('offline'); };
  assert.deepEqual(await readHistoryPage(unavailable, false), { state: 'failed' });
  assert.deepEqual(await readHistoryPage(unavailable, true), { state: 'cached' });
  const malformed = async () => JSON.parse('{"id":"no-messages"}');
  assert.deepEqual(await readHistoryPage(malformed, false), { state: 'failed' });
  const detail = { messages: [] };
  assert.deepEqual(await readHistoryPage(async () => detail, false), { state: 'ready', detail });
});

test('a history retry reads one page without repeating the switch', async () => {
  let reads = 0;
  const detail = { messages: [{ content: 'restored' }], history_older: { before: 42 } };
  const read = () => readHistoryPage(async () => {
    if (++reads === 1) throw new Error('not yet available');
    return detail;
  }, true);
  assert.deepEqual(await loadAfterSessionSwitch(Promise.resolve(true), () => true, read), { state: 'cached' });
  assert.equal(reads, 1);
  assert.deepEqual(await read(), { state: 'ready', detail });
  assert.equal(reads, 2);
});
