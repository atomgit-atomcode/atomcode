import test from 'node:test';
import assert from 'node:assert/strict';
import { hasTyped } from './typedForm.ts';

const form = (...fields: object[]) => hasTyped(fields as Element[]);

test('only text that differs from what a form opened with counts as typed', () => {
  assert.equal(hasTyped(undefined), false, 'no form is open');
  assert.equal(form({ value: '', defaultValue: '' }, { value: 'demo', defaultValue: 'demo' }), false, 'a name filled in for the person');
  assert.equal(form({ value: 'http' }, { value: '' }, {}), false, 'a list, a button and a fieldset');
  assert.equal(form({ value: '', defaultValue: '' }, { value: '{"mcpServers":{}}', defaultValue: '' }), true);
  assert.equal(form({ value: '', defaultValue: 'demo' }), true, 'a name taken out');
});
