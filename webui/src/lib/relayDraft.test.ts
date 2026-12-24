import { test } from 'node:test';
import assert from 'node:assert/strict';
import { saveRelayDraft, takeRelayDraft } from './relayDraft.ts';

test('pairing draft is single-use, expires and tolerates unavailable storage', (t) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'sessionStorage', original);
    else Reflect.deleteProperty(globalThis, 'sessionStorage');
  });
  let stored: string | null = null;
  const storage = {
    getItem: () => stored,
    setItem: (_key: string, data: string) => { stored = data; },
    removeItem: () => { stored = null; },
  };
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
  const draft = { routeTag: 'tag', session: 'A', text: 'draft', images: [], uncertain: true };
  assert.equal(saveRelayDraft(draft), true);
  assert.equal(takeRelayDraft()?.text, draft.text);
  assert.equal(takeRelayDraft(), null);
  stored = JSON.stringify({ ...draft, expires: Date.now() - 1 });
  assert.equal(takeRelayDraft(), null);
  assert.equal(stored, null);
  stored = '{';
  assert.equal(takeRelayDraft(), null);
  storage.setItem = () => { throw new Error('quota exceeded'); };
  assert.equal(saveRelayDraft(draft), false);
});
