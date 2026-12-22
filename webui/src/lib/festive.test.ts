import { test } from 'node:test';
import assert from 'node:assert';
import { seasonOn } from './festive.ts';

test('the decoration is up on its own days, first and last included', () => {
  const on = (y: number, m: number, d: number, h = 12) => seasonOn(new Date(y, m - 1, d, h));
  assert.equal(on(2026, 12, 31, 23), null);
  assert.equal(on(2027, 1, 1, 0), 'newyear');
  assert.equal(on(2027, 1, 10, 23), 'newyear');
  assert.equal(on(2027, 1, 11, 0), null);
  assert.equal(on(2027, 1, 31, 23), null);
  assert.equal(on(2027, 2, 1, 0), 'spring');
  assert.equal(on(2027, 2, 21, 23), 'spring');
  assert.equal(on(2027, 2, 22, 0), null);
  assert.equal(on(2028, 1, 1), null);
});
