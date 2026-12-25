import test from 'node:test';
import assert from 'node:assert/strict';
import { MAX_TOASTS, dismissToast, showToast, subscribeToasts, type ToastItem } from './toast.ts';

test('toasts are capped, deduplicated and dismissed one by one', () => {
  let seen: ToastItem[] = [];
  const stop = subscribeToasts(items => { seen = items; });
  for (let i = 0; i < MAX_TOASTS + 2; i++) showToast(`m${i}`);
  assert.deepEqual(seen.map(item => item.text), ['m2', 'm3', 'm4']);
  const again = showToast('m3');
  assert.deepEqual(seen.map(item => item.text), ['m2', 'm4', 'm3'], 'a repeat replaces the earlier copy');
  dismissToast(again);
  assert.deepEqual(seen.map(item => item.text), ['m2', 'm4']);
  const before = seen;
  dismissToast(again);
  assert.equal(seen, before, 'dismissing a gone toast publishes nothing');
  stop();
  showToast('late');
  assert.equal(seen, before, 'an unsubscribed listener hears nothing more');
});
