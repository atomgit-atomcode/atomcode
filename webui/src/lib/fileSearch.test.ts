import test from 'node:test';
import assert from 'node:assert/strict';
import { searchToken } from './fileSearch.ts';

test('a search is sent the way the daemon reads paths', () => {
  assert.equal(searchToken('  ./src/app ', '/work'), 'src/app');
  assert.equal(searchToken('src\\app', 'C:\\work'), 'src/app');
  assert.equal(searchToken('a\\b', '/work'), 'a\\b');
  assert.equal(searchToken('  ', '/work'), '');
});
