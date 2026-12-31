import test from 'node:test';
import assert from 'node:assert/strict';
import { parseDiff } from './diffLines.ts';

test('lines know their kind, number and language', () => {
  const lines = parseDiff(['diff --git a/a.sql b/a.sql', '--- a/a.sql', '+++ b/a.sql', '@@ -4,3 +4,3 @@ x', ' keep', '--- old comment', '+++ new', ' end',
    'diff --git a/b.ts b/b.ts', '--- a/b.ts', '+++ /dev/null', '@@ -1 +0,0 @@', '-gone', '\\ No newline at end of file', ''].join('\n'));
  assert.deepEqual(lines.map(l => [l.kind, l.line]), [['file', undefined], ['noise', undefined], ['noise', undefined], ['hunk', undefined],
    ['context', 4], ['removed', 5], ['added', 5], ['context', 6], ['file', undefined], ['noise', undefined], ['noise', undefined],
    ['hunk', undefined], ['removed', 1], ['header', undefined]]);
  assert.equal(lines[0].text, 'a.sql');
  assert.equal(lines[5].language, 'sql');
  assert.equal(lines[12].language, 'ts');
});

test('what a diff without lines says is kept', () => {
  assert.deepEqual(parseDiff('diff --git "a/a b.sh" "b/a b.sh"\nold mode 100644\nnew mode 100755\nBinary files a/x and b/x differ').map(l => [l.kind, l.text]),
    [['file', 'a b.sh'], ['header', 'old mode 100644'], ['header', 'new mode 100755'], ['header', 'Binary files a/x and b/x differ']]);
});
