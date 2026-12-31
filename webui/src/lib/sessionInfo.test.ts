import assert from 'node:assert/strict';
import test from 'node:test';
import { compactTokens, infoPlacement } from './sessionInfo.ts';
import { matchSkills } from './skillSearch.ts';

test('the panel takes space from the conversation only while both stay readable', () => {
  assert.equal(infoPlacement(390), 'over');
  assert.equal(infoPlacement(943), 'over');
  assert.equal(infoPlacement(944), 'shift');
  assert.equal(infoPlacement(1467), 'shift');
  assert.equal(infoPlacement(1468), 'free');
});

test('token counts stay short without rounding up to a wrong unit', () => {
  assert.deepEqual([0, 950, 29_400, 128_000, 999_400, 999_600, 1_048_576].map(compactTokens),
    ['0', '950', '29.4k', '128k', '999k', '1M', '1M']);
});

test('skill search needs every word and puts name matches first', () => {
  const skills = [{ name: 'notes', description: 'Review a release' }, { name: 'review', description: 'Look at the diff' }, { name: 'x', display_name: 'Deep Review' }];
  assert.deepEqual(matchSkills(skills, '/review').map(skill => skill.name), ['review', 'x', 'notes']);
  assert.deepEqual(matchSkills(skills, 'RELEASE review').map(skill => skill.name), ['notes']);
  assert.equal(matchSkills(skills, '  ').length, 3);
  assert.equal(matchSkills(skills, 'missing').length, 0);
});
