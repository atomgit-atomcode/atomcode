import assert from 'node:assert/strict';
import test from 'node:test';
import { approvalParts, visibleText } from './approvalView.ts';

test('a command is shown as itself, and its other arguments stay visible', () => {
  assert.deepEqual(approvalParts('bash', '{"command":"echo \\"a\\"\\nls","timeout":90}'), [
    { kind: 'command', text: 'echo "a"\nls' },
    { kind: 'field', name: 'timeout', value: '90' },
  ]);
});

test('an edit reads as a change, keeping shared lines plain', () => {
  assert.deepEqual(approvalParts('edit_file', { file_path: 'a.css', old_string: '.a {\n  width: 1px;\n}', new_string: '.a {\n  width: 2px;\n}', replace_all: true }), [
    { kind: 'file', path: 'a.css' },
    { kind: 'change', lines: [
      { mark: ' ', text: '.a {' }, { mark: '-', text: '  width: 1px;' }, { mark: '+', text: '  width: 2px;' }, { mark: ' ', text: '}' },
    ] },
    { kind: 'field', name: 'replace_all', value: 'true' },
  ]);
  assert.deepEqual(approvalParts('edit_file', { file_path: 'a', old_string: 'x\nx', new_string: 'x' })[1],
    { kind: 'change', lines: [{ mark: ' ', text: 'x' }, { mark: '-', text: 'x' }] });
});

test('no argument is dropped, whatever the tool or the types', () => {
  const args = { command: ['rm', '-rf'], file_path: 3, search: 'only half', nested: { a: null }, off: false, none: null };
  for (const tool of ['bash', 'edit_file', 'search_replace', 'mcp__x__y']) {
    assert.deepEqual(approvalParts(tool, args).map(part => part.kind === 'field' && part.name), Object.keys(args));
  }
  assert.deepEqual(approvalParts('bash', 'not json'), [{ kind: 'field', name: '', value: 'not json' }]);
});

test('characters that disguise a command are spelled out', () => {
  assert.equal(visibleText('ls \u202egpj.exe\u200b\r; rm\tx\ny'), 'ls \\u{202e}gpj.exe\\u{200b}\\u{000d}; rm\tx\ny');
  assert.equal(visibleText('a\u200db\u061cc\u3164d\u{e0041}\u{1f600}'), 'a\\u{200d}b\\u{061c}c\\u{3164}d\\u{e0041}\u{1f600}');
});

test('Windows line ends stay out of a change unless they are the change', () => {
  const lines = (before: string, after: string) => {
    const part = approvalParts('edit_file', { file_path: 'a', old_string: before, new_string: after })[1];
    return part.kind === 'change' ? part.lines.map(line => line.mark + line.text) : [];
  };
  assert.deepEqual(lines('a\r\nb\r\n', 'a\r\nc\r\n'), [' a', '-b', '+c', ' ']);
  assert.deepEqual(lines('a\r\n', 'a\n'), ['-a\\u{000d}', '+a', ' ']);
});
