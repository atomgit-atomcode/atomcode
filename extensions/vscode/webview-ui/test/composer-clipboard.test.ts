import assert from 'node:assert/strict';
import test from 'node:test';
import { pasteTextOnlyKeys, runEditCommand } from '../src/utils/composerClipboard';

function composer(answer: () => boolean) {
  const did: unknown[] = [];
  return {
    did,
    doc: { execCommand: (command: string) => { did.push(command); return answer(); } },
    input: {
      focus() { did.push('focus'); },
      setSelectionRange(start: number, end: number) { did.push([start, end]); },
    },
  };
}

test('a menu command works on what was selected when the menu opened', () => {
  const { did, doc, input } = composer(() => true);
  assert.equal(runEditCommand(doc, input, { start: 2, end: 5 }, 'cut'), true);
  assert.deepEqual(did, ['focus', [2, 5], 'cut']);
});

test('a refused command says so, however the host refuses it', () => {
  const refused = composer(() => false);
  assert.equal(runEditCommand(refused.doc, refused.input, null, 'paste'), false);
  const thrown = composer(() => { throw new Error('denied'); });
  assert.equal(runEditCommand(thrown.doc, thrown.input, null, 'paste'), false);
  assert.equal(runEditCommand(thrown.doc, null, null, 'paste'), false);
});

test('the paste-text-only keys are those of the machine', () => {
  assert.equal(pasteTextOnlyKeys('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)'), '⇧⌘V');
  assert.equal(pasteTextOnlyKeys('Mozilla/5.0 (Windows NT 10.0; Win64; x64)'), 'Ctrl+Shift+V');
  assert.equal(pasteTextOnlyKeys('Mozilla/5.0 (X11; Linux x86_64)'), 'Ctrl+Shift+V');
});
