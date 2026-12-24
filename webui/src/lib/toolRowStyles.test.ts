import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '../..');
const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

// Every rule whose selector list names `selector` exactly, declarations parsed
// into property → value. Matching by text would let `.tool-header` match a
// scoped `.x .tool-header` rule, and `width: 100%` match inside `max-width`.
const rules = (selector: string) =>
  [...css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter(([, selectors]) => selectors.split(',').some((s) => s.trim() === selector))
    .map(([, , body]) => {
      const props = new Map<string, string>();
      for (const decl of body.split(';')) {
        const at = decl.indexOf(':');
        if (at > 0) props.set(decl.slice(0, at).trim(), decl.slice(at + 1).trim());
      }
      return props;
    });

const declared = (selector: string) => {
  const found = rules(selector);
  assert.equal(found.length, 1, `exactly one top-level rule for ${selector}`);
  return found[0];
};

test('tool rows stay inside the conversation width when names or commands are long', () => {
  const body = declared('.tool-body');
  const header = declared('.tool-header');
  const name = declared('.tool-name');
  const secondary = declared('.tool-name-secondary');

  assert.equal(body.get('min-width'), '0');
  assert.equal(header.get('width'), '100%');
  assert.equal(header.get('max-width'), '100%');
  assert.equal(header.get('box-sizing'), 'border-box');
  assert.equal(header.get('min-width'), '0');
  assert.equal(header.get('overflow'), 'hidden');

  assert.equal(name.get('flex'), '0 1 auto');
  assert.match(name.get('max-width') ?? '', /^\d+%$/);
  assert.equal(name.get('min-width'), '0');
  assert.equal(name.get('overflow'), 'hidden');
  assert.equal(name.get('text-overflow'), 'ellipsis');
  assert.equal(name.get('white-space'), 'nowrap');

  assert.equal(secondary.get('flex'), '1 1 0%');
  assert.equal(secondary.get('min-width'), '0');
  assert.equal(secondary.get('overflow'), 'hidden');
  assert.equal(secondary.get('text-overflow'), 'ellipsis');
  assert.equal(secondary.get('white-space'), 'nowrap');
});
