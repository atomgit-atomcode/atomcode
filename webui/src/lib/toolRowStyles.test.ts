import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '../..');
const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

const block = (selector: string) =>
  css.match(new RegExp(`\\${selector}\\s*\\{([^}]*)\\}`))?.[1] ?? '';

test('tool rows stay inside the conversation width when names or commands are long', () => {
  const body = block('.tool-body');
  const header = block('.tool-header');
  const name = block('.tool-name');
  const secondary = block('.tool-name-secondary');

  assert.match(body, /min-width:\s*0/);
  assert.match(header, /width:\s*100%/);
  assert.match(header, /max-width:\s*100%/);
  assert.match(header, /box-sizing:\s*border-box/);
  assert.match(header, /min-width:\s*0/);
  assert.match(header, /overflow:\s*hidden/);

  assert.match(name, /flex:\s*0 1 auto/);
  assert.match(name, /max-width:\s*\d+%/);
  assert.match(name, /min-width:\s*0/);
  assert.match(name, /overflow:\s*hidden/);
  assert.match(name, /text-overflow:\s*ellipsis/);
  assert.match(name, /white-space:\s*nowrap/);

  assert.match(secondary, /flex:\s*1 1 0%/);
  assert.match(secondary, /min-width:\s*0/);
  assert.match(secondary, /overflow:\s*hidden/);
  assert.match(secondary, /text-overflow:\s*ellipsis/);
  assert.match(secondary, /white-space:\s*nowrap/);
});