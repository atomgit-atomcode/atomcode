import { test } from 'node:test';
import assert from 'node:assert/strict';
import { handBackDraft, OwnQueued } from './liveQueueHandBack.ts';

function memoryStorage() {
  const data = new Map<string, string>();
  return {
    data,
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => { data.set(key, value); },
    removeItem: (key: string) => { data.delete(key); },
  };
}

test('messages handed back in two batches keep the order they were queued in', () => {
  // A was steered out of the queue and withdrawn by the stop; B, still queued,
  // came back after the turn ended.
  let state = handBackDraft('a draft', '', 'A');
  state = handBackDraft(state.input, state.head, 'B');
  assert.equal(state.input, 'A\nB\na draft');
  assert.equal(state.head, 'A\nB');
});

test('a hand-back after the person changed what came back goes first', () => {
  const first = handBackDraft('', '', 'A');
  const state = handBackDraft('edited', first.head, 'B');
  assert.equal(state.input, 'B\nedited');
});

test('a draft that only begins with the same words is not split', () => {
  const first = handBackDraft('', '', 'fix');
  const state = handBackDraft('fixture', first.head, 'B');
  assert.equal(state.input, 'B\nfixture');
});

test('a reload still knows which queued messages are this tab\'s', () => {
  const storage = memoryStorage();
  new OwnQueued(storage).set('web-1', 'then this', []);
  const reloaded = new OwnQueued(storage);
  assert.ok(reloaded.has('web-1'));
  reloaded.delete('web-1');
  assert.equal(storage.data.size, 0);
  assert.ok(!new OwnQueued(storage).has('web-1'));
});

test('a session switch after a reload hands back only what is still waiting', () => {
  const storage = memoryStorage();
  const before = new OwnQueued(storage);
  before.set('web-1', 'still waiting', []);
  before.set('web-2', 'answered while away', []);
  const reloaded = new OwnQueued(storage);
  reloaded.set('web-3', 'queued after the reload', []);
  const back = reloaded.takeAll(new Set(['web-1']));
  assert.deepEqual(back.map((entry) => entry.text), ['still waiting', 'queued after the reload']);
  assert.equal(storage.data.size, 0);
});

test('a queue left running is not handed back, and only by its own session later', () => {
  const own = new OwnQueued(memoryStorage());
  own.set('web-1', 'queued in A', [{ media_type: 'image/png', data: 'x' }], 'A');
  own.leave();
  own.set('web-2', 'queued in B', [], 'B');
  assert.deepEqual(own.takeAll(new Set(), 'B').map((entry) => entry.text), ['queued in B']);
  assert.ok(own.has('web-1'));
  // The runtime of A hands it back on return, pictures from this tab's copy.
  assert.equal(own.take('web-1')?.images.length, 1);
  assert.equal(own.take('web-1'), undefined);
  // One A's runtime said nothing about has run meanwhile.
  own.set('web-3', 'ran while away', [], 'A');
  own.leave();
  assert.deepEqual(own.takeAll(new Set(), 'A'), []);
});

test('pictures over the quota are dropped from storage, never the words', () => {
  const storage = memoryStorage();
  const full = {
    ...storage,
    setItem: (key: string, value: string) => {
      if (value.includes('"data"')) throw new Error('QuotaExceededError');
      storage.setItem(key, value);
    },
  };
  new OwnQueued(full).set('web-1', 'with a picture', [{ media_type: 'image/png', data: 'x' }]);
  const reloaded = new OwnQueued(full);
  assert.ok(reloaded.has('web-1'));
  assert.deepEqual(reloaded.takeAll(new Set(['web-1'])), [{ text: 'with a picture', images: [], session: null }]);

});
