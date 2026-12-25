import { test } from 'node:test';
import assert from 'node:assert';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const root = process.cwd();

test('/ and @ menus share one quiet selection, without the brand colour', () => {
  const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');
  const rule = css.match(/\.slash-row\.active, \.slash-row:hover,\s*\.at-row\.active, \.at-row:hover \{([^}]*)\}/);
  assert.match(rule?.[1] ?? '', /--app-ghost-button-hover-background/);
  assert.doesNotMatch(css, /--app-command-menu/);
});

test('approval modes use canonical order and label bypass wire mode as Auto', () => {
  const selector = readFileSync(join(root, 'src/components/ModeSelector.tsx'), 'utf8');
  const messages = readFileSync(join(root, 'src/i18n.ts'), 'utf8');
  const build = selector.indexOf("val: 'build'");
  const acceptEdits = selector.indexOf("val: 'accept_edits'");
  const auto = selector.indexOf("val: 'bypass', label: 'mode.auto'");
  const plan = selector.indexOf("val: 'plan'");

  assert.ok(build >= 0);
  assert.ok(build < acceptEdits);
  assert.ok(acceptEdits < auto);
  assert.ok(auto < plan);
  assert.doesNotMatch(selector, /label:\s*'mode\.bypass'/);
  assert.match(messages, /'mode\.auto':\s*'Auto'/);
  assert.doesNotMatch(messages, /'mode\.bypass':/);
});
