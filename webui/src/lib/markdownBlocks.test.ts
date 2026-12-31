import test from 'node:test';
import assert from 'node:assert/strict';
import { marked } from 'marked';
import { splitMarkdown } from './markdownBlocks.ts';

const section = (n: number) => `## Part ${n}\n\nSome *text* with \`code\` and [a link](https://example.com/${n}).\n\n- one\n\n  nested paragraph\n- two\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\n\`\`\`ts\nconst a = ${n};\n\n\n## not a heading\n\`\`\`\n\n> quoted\n> text\n\n`;
const long = Array.from({ length: 60 }, (_, n) => section(n)).join('');

test('pieces render to exactly the page the whole document does', () => {
  const pieces = splitMarkdown(long);
  assert.ok(pieces.length > 3);
  assert.equal(pieces.map(piece => marked.parse(piece)).join(''), marked.parse(long));
});

test('growing text leaves every finished piece unchanged', () => {
  let previous: string[] = [];
  for (let end = 6000; end < long.length; end += 37) {
    const pieces = splitMarkdown(long.slice(0, end));
    if (previous.length > 1) assert.deepEqual(pieces.slice(0, previous.length - 1), previous.slice(0, -1));
    previous = pieces;
  }
});

test('documents whose blocks depend on each other stay whole', () => {
  assert.equal(splitMarkdown(`${long}\n[ref]: https://example.com\n`).length, 1);
  assert.equal(splitMarkdown(`<details>\n\n${long}\n</details>\n`).length, 1);
  assert.deepEqual(splitMarkdown('short'), ['short']);
});
