import test from 'node:test';
import assert from 'node:assert/strict';
import { parseDiff } from './diffLines.ts';

test('lines know their kind, number and language', () => {
  const lines = parseDiff(['diff --git a/a.sql b/a.sql', '--- a/a.sql', '+++ b/a.sql', '@@ -4,3 +4,3 @@ x', ' keep', '--- old comment', '+++ new', ' end',
    'diff --git a/b.ts b/b.ts', '--- a/b.ts', '+++ /dev/null', '@@ -1 +0,0 @@', '-gone', '\\ No newline at end of file', ''].join('\n'));
  assert.deepEqual(lines.map(l => [l.kind, l.line]), [['header', undefined], ['header', undefined], ['header', undefined], ['hunk', undefined],
    ['context', 4], ['removed', 5], ['added', 5], ['context', 6], ['header', undefined], ['header', undefined], ['header', undefined],
    ['hunk', undefined], ['removed', 1], ['header', undefined]]);
  assert.equal(lines[5].language, 'sql');
  assert.equal(lines[12].language, 'ts');
});
