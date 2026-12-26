import test from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { ask, hostQuestions } from './ask.ts';

const question = { title: 't', body: 'b', confirmLabel: 'yes', cancelLabel: 'no' };

test('only an explicit yes is a yes', async () => {
  assert.equal(await ask(question), false, 'nobody to ask');
  let shown: { answer: (yes: boolean) => void } | null = null;
  const stop = hostQuestions(next => { shown = next; });
  const first = ask(question);
  const second = ask(question);
  assert.equal(await first, false, 'a newer question answers the older one with no');
  shown!.answer(true);
  assert.equal(await second, true);
  assert.equal(shown, null, 'an answered question leaves the page');
  const third = ask(question);
  stop();
  assert.equal(await third, false, 'losing the host cancels');
});

test('the page never opens a browser dialog', () => {
  const root = fileURLToPath(new URL('..', import.meta.url));
  const sources = (readdirSync(root, { recursive: true }) as string[]).filter(name => /(?<!\.test)\.tsx?$/.test(name));
  assert.ok(sources.length > 100);
  assert.deepEqual(sources.filter(name => /\bwindow\.(confirm|alert|prompt)\(/.test(readFileSync(join(root, name), 'utf8'))), []);
});
