import { test } from 'node:test';
import assert from 'node:assert';
import { appendToolOutput, completedToolPatch, historyToolPatch, historyToolRow, settlePendingToolParts, toolIntent, toolResultStatus, updateToolProgress, upsertToolPart, type MsgPart, type ToolRow } from './toolRows.ts';
import { backgroundPresentation } from './backgroundTools.ts';

const tool = (id: string, over: Partial<ToolRow> = {}): ToolRow => ({
  id,
  name: 'grep',
  args: '"foo"',
  status: 'pending',
  ...over,
});

test('a new tool id is appended as a tool part', () => {
  const parts: MsgPart[] = [{ kind: 'text', text: 'hi' }];
  const next = upsertToolPart(parts, tool('a'));
  assert.equal(next.length, 2);
  assert.deepEqual(next[1], { kind: 'tool', tool: tool('a') });
});

test('replaying the SAME tool id updates in place — no duplicate row', () => {
  // The webui bug: a duplicate /live subscription re-delivers the same
  // tool_start, which must NOT create a second row.
  const parts: MsgPart[] = [{ kind: 'tool', tool: tool('a') }];
  const again = upsertToolPart(parts, tool('a', { status: 'done', duration_ms: 12 }));
  assert.equal(again.length, 1, 'same id must not append a second row');
  assert.equal(again[0].kind, 'tool');
  const t = (again[0] as { kind: 'tool'; tool: ToolRow }).tool;
  assert.equal(t.status, 'done');
  assert.equal(t.duration_ms, 12);
  assert.equal(t.name, 'grep'); // prior fields preserved via merge
});

test('distinct tool ids each keep their own row (genuine repeat calls)', () => {
  // Different call_ids = different logical calls (e.g. across goal rounds) and
  // must stay as separate rows — dedup is by id, never by name+args.
  let parts: MsgPart[] = [];
  parts = upsertToolPart(parts, tool('a'));
  parts = upsertToolPart(parts, tool('b'));
  assert.equal(parts.length, 2);
});

test('upsertToolPart replaces live progress instead of accumulating it', () => {
  const first = updateToolProgress([{ kind: 'tool', tool: tool('a') }], 'a', 'round 1 · thinking');
  const second = updateToolProgress(first, 'a', 'round 2 · read_file');
  const current = second[0].kind === 'tool' ? second[0].tool : undefined;

  assert.equal(current?.progress, 'round 2 · read_file');
});

test('non-tool parts and ordering are preserved', () => {
  const parts: MsgPart[] = [
    { kind: 'text', text: 'before' },
    { kind: 'tool', tool: tool('a') },
  ];
  const next = upsertToolPart(parts, tool('a', { status: 'done' }));
  assert.equal(next.length, 2);
  assert.deepEqual(next[0], { kind: 'text', text: 'before' });
});

test('partial review result is incomplete rather than a clean success or generic failure', () => {
  assert.equal(toolResultStatus(false, 'Code review incomplete (MaxRounds)'), 'incomplete');
});

test('search progress updates only its pending card and cannot revive a finished call', () => {
  let parts: MsgPart[] = [{ kind: 'tool', tool: tool('search') }, { kind: 'tool', tool: tool('other') }];
  parts = updateToolProgress(parts, 'search', 'Searching · 1s elapsed · linked');
  assert.equal(parts[0].kind === 'tool' && parts[0].tool.progress, 'Searching · 1s elapsed · linked');
  assert.equal(parts[1].kind === 'tool' && parts[1].tool.progress, undefined);
  parts = upsertToolPart(parts, tool('search', { status: 'done', output: 'No matches' }));
  parts = updateToolProgress(parts, 'search', 'late search activity');
  assert.equal(parts[0].kind === 'tool' && parts[0].tool.progress, undefined);
  assert.equal(parts[0].kind === 'tool' && parts[0].tool.status, 'done');
});

test('unchanged, unknown and late progress preserve the existing array and rows', () => {
  const parts: MsgPart[] = [
    { kind: 'tool', tool: tool('a', { progress: 'ping' }) },
    { kind: 'tool', tool: tool('b', { status: 'done' }) },
  ];
  assert.strictEqual(updateToolProgress(parts, 'a', 'ping'), parts);
  for (const id of ['b', 'unknown', '']) assert.strictEqual(updateToolProgress(parts, id, 'late'), parts);
  const changed = updateToolProgress(parts, 'a', 'pong');
  assert.notStrictEqual(changed, parts);
  assert.strictEqual(changed[1], parts[1]);
});

test('unkeyed chunks append in order to the only open call and never overwrite a result', () => {
  const parts: MsgPart[] = [
    { kind: 'tool', tool: tool('a') },
    { kind: 'tool', tool: tool('b', { status: 'done', output: 'complete' }) },
  ];
  const next = appendToolOutput(appendToolOutput(parts, 'first\n'), 'second');
  assert.equal(next[0].kind === 'tool' && next[0].tool.output, 'first\nsecond');
  assert.strictEqual(next[1], parts[1]);
  assert.strictEqual(appendToolOutput(next, ''), next);
  const settled = settlePendingToolParts(next);
  assert.strictEqual(appendToolOutput(settled, 'late'), settled);
});

test('ambiguous output is skipped while keyed progress and results remain immediate', () => {
  for (const status of ['pending', 'waiting_approval'] as const) {
    const parts: MsgPart[] = [{ kind: 'tool', tool: tool('a') }, { kind: 'tool', tool: tool('b', { status }) }];
    assert.strictEqual(appendToolOutput(parts, 'ambiguous'), parts);
    const progress = updateToolProgress(parts, 'a', 'heartbeat');
    assert.equal(progress[0].kind === 'tool' && progress[0].tool.progress, 'heartbeat');
    const result = upsertToolPart(progress, tool('a', completedToolPatch(true, 'final')));
    assert.equal(result[0].kind === 'tool' && result[0].tool.output, 'final');
    assert.strictEqual(result[1], parts[1]);
  }
});

test('an unmatched history call stays incomplete until its full result arrives', () => {
  const call = historyToolRow({ id: 'a', name: 'bash', arguments: '{"command":"verify"}', display: '' });
  assert.equal(call.status, 'incomplete');
  assert.equal(call.output, undefined);
  const content = 'validation failed\n  at main.ts:5\n  at run.ts:17\n';
  const images = [{ media_type: 'image/png', data: 'FIRST' }];
  const patch = historyToolPatch({ call_id: 'a', summary: 'validation failed', success: false, line_count: 3, images }, content);
  assert.equal(patch.status, 'error');
  assert.equal(patch.output, content);
  assert.deepEqual(patch.images, images);
  assert.equal(patch.outputIsSummary, undefined);
});

test('a restored background poll reads the final status even if the preview looks successful', () => {
  const call = historyToolRow({ id: 'a', name: 'bash_poll', arguments: '{"job_id":"j"}', display: '' });
  const result = { call_id: 'a', summary: 'build started', success: true, line_count: 3 };
  const content = 'build started\nerror: missing source\nstatus: exited (code 17)\n';
  const restored = { ...call, ...historyToolPatch(result, content) };
  assert.equal(restored.status, 'done');
  assert.equal(backgroundPresentation(restored)?.cls, 'error');
  assert.deepEqual(backgroundPresentation(restored)?.params, { code: '17' });
});

test('a missing display payload is explicitly marked as a summary; whitespace is preserved', () => {
  const result = { call_id: 'a', summary: 'first line…', success: false, line_count: 3 };
  for (const missing of [undefined, '']) {
    const patch = historyToolPatch(result, missing);
    assert.equal(patch.outputIsSummary, true);
    assert.equal(patch.output, result.summary);
    assert.equal(patch.status, 'error');
  }
  assert.equal(historyToolPatch(result, '\n  ').output, '\n  ');
  assert.equal(historyToolPatch(result, '\n  ').outputIsSummary, undefined);
});


test('turn termination settles only open tools and discards their activity', () => {
  const parts: MsgPart[] = [
    { kind: 'text', text: 'partial reply' },
    { kind: 'tool', tool: tool('open', { progress: 'Searching', output: 'partial output' }) },
    { kind: 'tool', tool: tool('approved', { status: 'waiting_approval' }) },
    { kind: 'tool', tool: tool('done', { status: 'done', output: 'result' }) },
  ];
  const settled = settlePendingToolParts(parts);
  assert.deepEqual(settled[0], parts[0]);
  for (const index of [1, 2]) {
    assert.equal(settled[index].kind === 'tool' && settled[index].tool.status, 'incomplete');
    assert.equal(settled[index].kind === 'tool' && settled[index].tool.progress, undefined);
  }
  assert.equal(settled[1].kind === 'tool' && settled[1].tool.output, 'partial output');
  assert.deepEqual(settled[3], parts[3]);
  assert.deepEqual(updateToolProgress(settled, 'open', 'late progress'), settled);
});

test('live and history result patches preserve ordered pictures and failure without stale activity', () => {
  const images = [{ media_type: 'image/png', data: 'FIRST' }, { media_type: 'image/jpeg', data: 'SECOND' }];
  const patch = completedToolPatch(false, 'captured but incomplete', images, 12);
  assert.deepEqual(patch.images, images);
  assert.equal(patch.status, 'error');
  assert.equal(patch.output, 'captured but incomplete');
  assert.equal(patch.progress, undefined);
  assert.equal(patch.duration_ms, 12);
  assert.equal(completedToolPatch(true, 'old text-only result').images, undefined);
});

test('an edit result carries its line counts only when it succeeded', () => {
  const stats = { additions: 3, deletions: 1 };
  assert.deepEqual(completedToolPatch(true, 'Edited a.vue (1 replacement)', undefined, 5, stats).diffStats, stats);
  assert.equal(completedToolPatch(false, 'edit_file: old_string not found', undefined, 5, stats).diffStats, undefined);
  // A result from a daemon that does not count yet shows no numbers.
  assert.equal(completedToolPatch(true, 'Edited a.vue (1 replacement)').diffStats, undefined);
});

test('a call that states its reason hands it to the row as the heading', () => {
  // The same argument the TUI reads: `intent` rides in the call's own args and
  // is stripped only before the tool runs.
  assert.equal(
    toolIntent('{"command":"cargo test","intent":"跑一遍编译门"}'),
    '跑一遍编译门',
  );
});

test('a reason is flattened onto the single line the row has', () => {
  assert.equal(toolIntent('{"intent":"第一行\\n第二行"}'), '第一行 第二行');
});

test('no reason keeps the plain name+detail row', () => {
  // Absent, blank, non-string and not-JSON all mean the same thing: draw what
  // the row drew before a reason existed (an older session, or a model that
  // ignored the guide).
  assert.equal(toolIntent('{"command":"ls"}'), undefined);
  assert.equal(toolIntent('{"intent":"   "}'), undefined);
  assert.equal(toolIntent('{"intent":{"why":"because"}}'), undefined);
  assert.equal(toolIntent(''), undefined);
  assert.equal(toolIntent('not json'), undefined);
});

test('a historical result with neither content nor summary still restores safely', () => {
  const malformed = historyToolPatch(
    { call_id: 'c', success: false, summary: undefined as unknown as string, line_count: 0 },
    undefined,
  );
  assert.equal(malformed.output, '');
  assert.equal(malformed.status, 'error');
  assert.equal(malformed.outputIsSummary, undefined);
  const summaryOnly = historyToolPatch(
    { call_id: 'c', success: true, summary: 'first line', line_count: 1 },
    undefined,
  );
  assert.equal(summaryOnly.output, 'first line');
  assert.equal(summaryOnly.outputIsSummary, true);
});
