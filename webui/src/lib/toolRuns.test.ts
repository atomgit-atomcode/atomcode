import test from 'node:test';
import assert from 'node:assert/strict';
import { createRunChoices, groupToolRuns, needsAttention, summarizeRun } from './toolRuns.ts';
import type { MsgPart, ToolRow } from './toolRows.ts';

const tool = (id: string, name = 'bash', args: object = {}, status: ToolRow['status'] = 'done'): MsgPart =>
  ({ kind: 'tool', tool: { id, name, args: JSON.stringify(args), status } });
const text = (value: string): MsgPart => ({ kind: 'text', text: value });
const assistant = (...parts: MsgPart[]) => ({ role: 'assistant', parts });
const user = { role: 'user', parts: [text('go')] };
const never = () => false;
const ids = (runs: ReturnType<typeof groupToolRuns>) => [...runs.byFirst].map(([key, run]) => [key.id, run.map(t => t.id)]);

test('steps join across model rounds until something is said', () => {
  const runs = groupToolRuns([user, assistant(tool('a')), assistant(text(' \n'), tool('b')), assistant(text('Found it.'), tool('c'))], never);
  assert.deepEqual(ids(runs), [['a', ['a', 'b']]]);
  assert.deepEqual([...runs.hidden].map(row => row.id), ['b']);
});

test('a user message, a notice and an archived page each end a run', () => {
  assert.deepEqual(ids(groupToolRuns([assistant(tool('a')), user, assistant(tool('b'))], never)), []);
  assert.deepEqual(ids(groupToolRuns([assistant(tool('a'), { kind: 'notice', text: 'compacted' }, tool('b'))], never)), []);
  assert.deepEqual(ids(groupToolRuns([assistant(tool('a')), { ...assistant(), archiveKey: 'k' }, assistant(tool('b'))], never)), []);
});

test('a hidden step neither counts nor splits a run', () => {
  const runs = groupToolRuns([assistant(tool('a'), tool('todo', 'todo'), tool('b'))], t => t.name === 'todo');
  assert.deepEqual(ids(runs), [['a', ['a', 'b']]]);
});

test('a run cut by the edge of a page stays as rows; whole ones beside it still join', () => {
  const page = [assistant(tool('a'), tool('b')), assistant(text('Next.'), tool('c'), tool('d')), assistant(text('Then.'), tool('e'), tool('f'))];
  assert.deepEqual(ids(groupToolRuns(page, never, new Set([0, 3]))), [['c', ['c', 'd']]]);
  assert.deepEqual(ids(groupToolRuns([assistant(tool('a'), tool('b')), assistant(tool('c'), tool('d'))], never, new Set([1]))), []);
});

test('a summary counts files once, calls every time, and failures apart', () => {
  const run = [tool('1', 'read_file', { file_path: 'a.ts' }), tool('2', 'read_file', { file_path: 'a.ts' }), tool('3', 'grep'), tool('4', 'grep'),
    tool('5', 'edit_file', { file_path: 'a.ts' }), tool('6', 'edit_file', { file_path: 'b.ts' }), tool('7', 'bash', {}, 'error'),
    tool('8', 'mcp__x__y')].map(part => (part as { tool: ToolRow }).tool);
  assert.deepEqual(summarizeRun(run), { failed: 1, counts: [{ kind: 'read', count: 1 }, { kind: 'search', count: 2 },
    { kind: 'edit', count: 2 }, { kind: 'run', count: 1 }, { kind: 'other', count: 1 }] });
});

test('a repeated id can lead one run and be hidden inside a different turn', () => {
  const first = [{ id: 'a' }, { id: 'b' }].map(({ id }) => ({ id, name: 'bash', args: '{}', status: 'done' as const }));
  const second = first.slice().reverse().map(row => ({ ...row }));
  const parts = (rows: ToolRow[]) => rows.map(tool => ({ kind: 'tool' as const, tool }));
  const runs = groupToolRuns([user, assistant(...parts(first)), user, assistant(...parts(second))], never);
  assert.deepEqual(runs.byFirst.get(first[0]), first);
  assert.deepEqual(runs.byFirst.get(second[0]), second);
  assert.equal(runs.hidden.has(first[0]), false);
  assert.equal(runs.hidden.has(second[0]), false);
  assert.equal(runs.hidden.has(first[1]), true);
  assert.equal(runs.hidden.has(second[1]), true);
});

test('manual choices survive rehydration, stay within a session/turn, and evict older choices', () => {
  const choices = createRunChoices(2);
  const call: ToolRow = { id: 'shared', name: 'read', args: '{}', status: 'done' };
  choices.set('a', 'one', [call], true);
  assert.equal(choices.get('a', 'one', [{ ...call }]), true);
  assert.equal(choices.get('b', 'one', [call]), undefined);
  assert.equal(choices.get('a', 'two', [call]), undefined);
  choices.set('b', 'one', [call], false);
  choices.set('a', 'two', [call], true);
  assert.equal(choices.get('a', 'one', [call]), undefined);
  assert.equal(choices.get('b', 'one', [call]), false);
  assert.equal(choices.get('a', 'two', [call]), true);
});

test('compact runs retain unresolved steps, failures and stopped jobs, without changing successful poll status', () => {
  const call: ToolRow = { id: 'read', name: 'read_file', args: '{}', status: 'done' };
  const failed = { ...call, name: 'bash_poll', output: 'test failure\nstatus: exited (code 3)' };
  assert.equal(needsAttention(call), false);
  for (const status of ['incomplete', 'error', 'pending', 'waiting_approval'] as const) {
    assert.equal(needsAttention({ ...call, status }), true);
  }
  assert.equal(needsAttention(failed), true);
  assert.equal(needsAttention({ ...failed, output: 'status: killed' }), true);
  assert.equal(needsAttention({ ...failed, output: 'status: exited (code 0)' }), false);
  assert.equal(needsAttention({ ...failed, name: 'read_file' }), false);
  assert.equal(summarizeRun([call, failed]).failed, 1);
  assert.equal(failed.status, 'done');
});
