import { test } from 'node:test';
import assert from 'node:assert';
import { previewSeason, seasonOn } from './festive.ts';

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

test('a decoration can be asked for by name, and only by a name it has', () => {
  assert.equal(previewSeason('?token=x&festive=spring'), 'spring');
  assert.equal(previewSeason('?festive=newyear'), 'newyear');
  assert.equal(previewSeason('?festive=christmas'), null);
  assert.equal(previewSeason(''), null);
});
