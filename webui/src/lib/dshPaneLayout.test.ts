import assert from 'node:assert/strict';
import test from 'node:test';
import { canSplitDshPane } from './dshPaneLayout.ts';

test('a split requires one populated dock pane and names that pane', () => {
  assert.equal(canSplitDshPane(new Set(), 'workbench', 800), false);
  assert.equal(canSplitDshPane(new Set(['secondary']), 'workbench', 800), false);
  assert.equal(canSplitDshPane(new Set(['secondary']), 'secondary', 800), true);
  assert.equal(canSplitDshPane(new Set(['workbench', 'secondary']), 'secondary', 800), false);
});

test('measured halves fit after deducting the divider, an unmeasured pane is eligible', () => {
  const occupied = new Set(['workbench']);
  assert.equal(canSplitDshPane(occupied, 'workbench', 207), false);
  assert.equal(canSplitDshPane(occupied, 'workbench', 208), true);
  assert.equal(canSplitDshPane(occupied, 'workbench', 0), true);
});
