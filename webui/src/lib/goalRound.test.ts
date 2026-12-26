import assert from 'node:assert/strict';
import test from 'node:test';
import { goalRoundKey, goalRoundOpening } from './goalRound.ts';

const goal = { control_id: 'g', round: 0, condition: 'Finish the tests', active: true };
const reply = { role: 'assistant', parts: [{ kind: 'text' }] };

test('the first round shows the goal, also in an empty conversation', () => {
  assert.deepEqual(goalRoundOpening(goal, null, []), { round: 'g:0', prompt: 'Finish the tests' });
  assert.deepEqual(goalRoundOpening(goal, null, [reply]), { round: 'g:0', prompt: 'Finish the tests' });
});

test('a later round only starts a new reply', () => {
  assert.deepEqual(goalRoundOpening({ ...goal, round: 2 }, 'g:1', [reply]), { round: 'g:2', prompt: undefined });
});

test('nothing is added for a round on screen, a typed turn, or no active goal', () => {
  assert.equal(goalRoundOpening(goal, goalRoundKey(goal), [reply]), null);
  assert.equal(goalRoundOpening(goal, null, [{ role: 'user', parts: [{}] }, { role: 'assistant', parts: [] }]), null);
  assert.equal(goalRoundOpening({ ...goal, active: false }, null, []), null);
  assert.equal(goalRoundOpening(null, null, []), null);
});
