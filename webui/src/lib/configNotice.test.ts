import test, { beforeEach } from 'node:test';
import assert from 'node:assert/strict';
import { configRead, configUnreadable, dismissConfigProblem, subscribeConfigProblem, type ConfigProblem } from './configNotice.ts';

const store = new Map<string, string>();
(globalThis as { localStorage?: unknown }).localStorage = {
  getItem: (key: string) => store.get(key) ?? null,
  setItem: (key: string, value: string) => { store.set(key, value); },
  removeItem: (key: string) => { store.delete(key); },
};
let shown: ConfigProblem | null = null;
subscribeConfigProblem(problem => { shown = problem; });
beforeEach(() => { store.clear(); configRead([]); });

test('ignored settings are shown until closed, and closed ones stay closed', () => {
  configRead(['a', 'b']);
  assert.deepEqual(shown, { kind: 'ignored', lines: ['a', 'b'] });
  dismissConfigProblem();
  assert.equal(shown, null);
  configRead(['a', 'b']);
  assert.equal(shown, null, 'the same ones are not said again');
  configRead(['a', 'c']);
  assert.deepEqual(shown, { kind: 'ignored', lines: ['a', 'c'] }, 'different ones are');
});

test('a fixed file takes the notice away, and the same mistake later is news', () => {
  configRead(['a']);
  dismissConfigProblem();
  configRead([]);
  configRead(['a']);
  assert.deepEqual(shown, { kind: 'ignored', lines: ['a'] });
  configRead([]);
  assert.equal(shown, null);
});

test('an unreadable file is said again on the next load', () => {
  configUnreadable('cannot parse');
  dismissConfigProblem();
  assert.equal(shown, null);
  configUnreadable('cannot parse');
  assert.deepEqual(shown, { kind: 'unreadable', message: 'cannot parse' });
});

test('an older daemon that sends no warnings shows nothing', () => {
  configRead(undefined);
  assert.equal(shown, null);
});
