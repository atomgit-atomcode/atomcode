import assert from 'node:assert/strict';
import test from 'node:test';
import { groupSkills } from './skillSearch.ts';

test('skills are grouped by plugin, those of no plugin first', () => {
  const groups = groupSkills([{ name: 'npu:tune' }, { name: 'review' }, { name: 'npu:profile:deep' }, { name: 'docs:write' }]);
  assert.deepEqual(groups.map(group => [group.plugin, group.skills.map(item => item.short)]), [
    ['', ['review']],
    ['npu', ['tune', 'profile:deep']],
    ['docs', ['write']],
  ]);
});
