import assert from 'node:assert/strict';
import test from 'node:test';
import { sessionLabel } from './sessionLabel.ts';

test('only a generated name is replaced', () => {
  const label = (name?: string) => sessionLabel({ id: 'abc', name }, 'Untitled');
  assert.equal(label('session-abc'), 'Untitled');
  assert.equal(label('session-1798220417'), 'Untitled');
  assert.equal(label('session-d3f1405c-a13f-4e7d-9c1b-0123456789ab'), 'Untitled');
  assert.equal(label(undefined), 'Untitled');
  assert.equal(label('session-notes'), 'session-notes');
  assert.equal(label('修复登录'), '修复登录');
});
