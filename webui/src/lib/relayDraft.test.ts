import { test } from 'node:test';
import assert from 'node:assert/strict';
import { BEFORE_REPAIR, canReplacePairing, saveRelayDraft, takeRelayDraft } from './relayDraft.ts';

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

test('the page is only left once the composer has answered', async (t) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'window');
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'window', original);
    else Reflect.deleteProperty(globalThis, 'window');
  });
  const window = new EventTarget();
  Object.defineProperty(globalThis, 'window', { configurable: true, value: window });
  assert.equal(await canReplacePairing(), true, 'nothing to lose');
  let answer!: (yes: boolean) => void;
  window.addEventListener(BEFORE_REPAIR, event => {
    (event as CustomEvent<Promise<boolean>[]>).detail.push(new Promise(resolve => { answer = resolve; }));
  });
  const refused = canReplacePairing();
  answer(false);
  assert.equal(await refused, false);
  const accepted = canReplacePairing();
  answer(true);
  assert.equal(await accepted, true);
});
