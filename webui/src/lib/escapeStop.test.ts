import assert from 'node:assert/strict';
import test from 'node:test';
import { isPlainEscape, type StopKey } from './escapeStop.ts';

const escape: StopKey = { key: 'Escape', repeat: false, defaultPrevented: false, isComposing: false, keyCode: 27,
  altKey: false, ctrlKey: false, shiftKey: false, metaKey: false };

test('only a plain Escape stops a turn', () => {
  assert.ok(isPlainEscape(escape));
  for (const other of [{ key: 'Enter' }, { repeat: true }, { defaultPrevented: true }, { isComposing: true },
    { keyCode: 229 }, { altKey: true }, { ctrlKey: true }, { shiftKey: true }, { metaKey: true }]) {
    assert.ok(!isPlainEscape({ ...escape, ...other }), JSON.stringify(other));
  }
});
