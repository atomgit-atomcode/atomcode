import test from 'node:test';
import assert from 'node:assert/strict';
import { filesByAssistantIndex, recordedArtifacts, type TurnFiles, artifactDisplayPath, artifactsByAssistantIndex, resolveArtifactPath, workspaceRelativePath } from './turnArtifacts.ts';

test('artifact labels use the workspace boundary and preserve outside paths', () => {
  assert.equal(artifactDisplayPath('/repo/src/file.ts', '/repo'), 'src/file.ts');
  assert.equal(artifactDisplayPath('/repository/file.ts', '/repo'), '/repository/file.ts');
  assert.equal(artifactDisplayPath('C:\\Repo\\src\\file.ts', 'c:/repo/'), 'src/file.ts');
  assert.equal(artifactDisplayPath('./src/file.ts'), 'src/file.ts');
  assert.equal(artifactDisplayPath('/repo/中文 图片.png', '/repo'), '中文 图片.png');
});

const tool = (name: string, args: unknown, status: 'done' | 'error' = 'done') => ({
  kind: 'tool' as const,
  tool: {
    id: `${name}-${JSON.stringify(args)}`,
    name,
    args: JSON.stringify(args),
    status,
    output: status === 'done' ? 'ok' : 'failed',
  },
});

test('collects only successful mutation paths for a complete assistant turn', () => {
  const result = artifactsByAssistantIndex([
    { role: 'user', parts: [{ kind: 'text', text: 'build it' }] },
    { role: 'assistant', parts: [tool('write_file', { file_path: 'docs/a.md' })] },
    { role: 'system', parts: [{ kind: 'notice', text: 'compacted' }] },
    { role: 'assistant', parts: [
      tool('edit_file', { file_path: 'docs/a.md' }),
      tool('write_file', { file_path: 'site/index.html' }),
      tool('write_file', { file_path: 'failed.txt' }, 'error'),
      tool('read_file', { file_path: 'input.txt' }),
    ] },
  ]);

  assert.deepEqual(result.get(3), [
    { path: 'docs/a.md', label: 'a.md' },
    { path: 'site/index.html', label: 'index.html' },
  ]);
});

test('collects only files actually changed by search_replace', () => {
  const changed = tool('search_replace', { path: 'src', search: 'old', replace: 'new' });
  changed.tool.output = [
    "Replaced 'old' → 'new': 3 replacements across 2 files.",
    '  /repo/src/a.ts (1 replacements)',
    '  C:\\repo\\src\\b.ts (2 replacements)',
  ].join('\n');
  const noMatches = tool('search_replace', { path: 'docs', search: 'old', replace: 'new' });
  noMatches.tool.output = "No matches for 'old' in /repo/docs (4 files scanned).";

  const result = artifactsByAssistantIndex([{
    role: 'assistant',
    parts: [changed, noMatches],
  }]);

  assert.deepEqual(result.get(0), [
    { path: '/repo/src/a.ts', label: 'a.ts' },
    { path: 'C:\\repo\\src\\b.ts', label: 'b.ts' },
  ]);
});

test('collects parallel edits and accepts Windows paths', () => {
  const result = artifactsByAssistantIndex([
    { role: 'assistant', parts: [tool('parallel_edit_files', {
      files: [{ path: 'src/a.ts' }, { path: 'C:\\repo\\b.ts' }],
    })] },
  ]);
  assert.deepEqual(result.get(0), [
    { path: 'src/a.ts', label: 'a.ts' },
    { path: 'C:\\repo\\b.ts', label: 'b.ts' },
  ]);
});

test('does not report a hydrated call that has no authoritative tool result', () => {
  const result = artifactsByAssistantIndex([{
    role: 'assistant',
    parts: [{
      kind: 'tool',
      tool: {
        id: 'orphan',
        name: 'write_file',
        args: JSON.stringify({ file_path: 'not-confirmed.md' }),
        status: 'done',
      },
    }],
  }]);
  assert.deepEqual(result.get(0), []);
});

test('resolves a relative artifact against the working directory the page shows', () => {
  assert.equal(resolveArtifactPath('notes.md', '/storage/emulated/0/AtomCode'), '/storage/emulated/0/AtomCode/notes.md');
  assert.equal(resolveArtifactPath('notes.md', '/storage/emulated/0/AtomCode/'), '/storage/emulated/0/AtomCode/notes.md');
});

test('leaves an absolute artifact alone, and a tilde one for the daemon', () => {
  assert.equal(resolveArtifactPath('/tmp/report.md', '/repo'), '/tmp/report.md');
  // The page cannot know the agent's HOME (on Android it is the product
  // directory), so a `~` path stays as it is — `/fs/open` resolves it there.
  assert.equal(resolveArtifactPath('~/out.md', '/repo'), '~/out.md');
});

test('an artifact with no working directory and no anchor is returned unchanged', () => {
  assert.equal(resolveArtifactPath('notes.md', ''), 'notes.md');
  assert.equal(resolveArtifactPath('  ', '/repo'), '');
});

test('archived tool metadata preserves full-turn artifact links without resident outputs', () => {
  const messages = [
    { role: 'assistant' as const, parts: [], archiveArtifacts: [{ path: '/project/a.ts', label: 'a.ts' }] },
    { role: 'assistant' as const, parts: [] },
  ];
  assert.deepEqual(artifactsByAssistantIndex(messages).get(1), [{ path: '/project/a.ts', label: 'a.ts' }]);
});


test('workspace opening stays inside the owning cwd across platform path forms', () => {
  for (const [path, cwd, expected] of [
    ['/repo/src/a.ts', '/repo', 'src/a.ts'],
    ['./src/a.ts', '/repo', 'src/a.ts'],
    ['docs/notes/../image.png', '/repo', null],
    ['/repo/docs/../image.png', '/repo', null],
    ['C:\\Repo\\src\\a.ts', 'c:/repo', 'src/a.ts'],
    ['/repository/a.ts', '/repo', null],
    ['../a.ts', '/repo', null],
    ['/repo/src/../../a.ts', '/repo', null],
    ['~/a.ts', '/repo', null],
    ['//server/share/a.ts', '/repo', null],
    ['.', '/repo', null],
    ['/repo/中文 图片.png', '/repo', '中文 图片.png'],
  ] as const) assert.equal(workspaceRelativePath(path, cwd), expected, path);
});

test('recorded turn files override tool paths, preserve binary markers and distinguish old, empty and unavailable', () => {
  const legacy = [{ path: 'guess.txt', label: 'guess.txt' }];
  const file = { path: 'docs/说明.txt', additions: 5, deletions: 3, binary: false };
  const image = { path: 'cover.png', additions: 0, deletions: 0, binary: true };
  const changes: TurnFiles = { status: 'measured', files: [file, image] };
  assert.deepEqual(recordedArtifacts(changes, legacy), [
    { path: file.path, label: '说明.txt', measured: file },
    { path: image.path, label: 'cover.png', measured: image },
  ]);
  assert.deepEqual(recordedArtifacts(undefined, legacy), legacy);
  assert.deepEqual(recordedArtifacts({ status: 'measured', files: [] }, legacy), []);
  assert.deepEqual(recordedArtifacts({ status: 'unavailable' }, legacy), legacy);
  const totals: TurnFiles = { status: 'summarized', count: 25000, additions: 8, deletions: 3, binary: 2 };
  assert.deepEqual(recordedArtifacts(totals, legacy), legacy);
});

test('file changes bind by live ID or unique restored time and never by repeated prompt text', () => {
  const a = { status: 'measured' as const, files: [] };
  const b = { status: 'unavailable' as const };
  const assistant = { role: 'assistant' as const, parts: [] };
  const user = { role: 'user' as const, parts: [] };
  const files = filesByAssistantIndex([
    { ...user, turnId: 1, ts: 20 }, assistant, assistant,
    { ...user, ts: 20 }, assistant,
    { ...user, ts: 30 }, assistant,
    { ...user, turnId: 5 }, assistant,
    { ...user, turnId: 1, retainedHistory: true }, assistant,
    user, assistant,
  ], [
    { turn_id: 1, started_at: 10, undone: false, file_changes: a },
    { turn_id: 2, started_at: 20, undone: false, file_changes: b },
    { turn_id: 3, started_at: 30, undone: false, file_changes: b },
    { turn_id: 4, started_at: 30, undone: false, file_changes: a },
    { turn_id: 5, started_at: 50, undone: true, file_changes: a },
  ]);
  assert.deepEqual([...files], [[1, a], [2, a], [4, b]]);
});

test('what a turn changed is listed once, under its last answer', () => {
  const file = { path: 'a.txt', additions: 1, deletions: 0, binary: false };
  const changes: TurnFiles = { status: 'measured', files: [file] };
  const assistant = { role: 'assistant' as const, parts: [] };
  const user = (turnId: number) => ({ role: 'user' as const, parts: [], turnId });
  const listed = (messages: Parameters<typeof filesByAssistantIndex>[0], files: TurnFiles = changes) =>
    [...filesByAssistantIndex(messages, [{ turn_id: 1, undone: false, file_changes: files }, { turn_id: 2, undone: false, file_changes: changes }])]
      .map(([index, found]) => [index, found.status === 'measured' ? found.files.length : found.status]);
  assert.deepEqual(listed([user(1), assistant, user(1), assistant, assistant, user(1), assistant, user(2), assistant]),
    [[1, 0], [3, 0], [4, 0], [6, 1], [8, 1]]);
  // A last message that nothing answered leaves the list where it was.
  assert.deepEqual(listed([user(1), assistant, user(1), user(2), assistant]), [[1, 1], [4, 1]]);
  assert.deepEqual(listed([user(1), assistant, user(1), assistant], { status: 'unavailable' }), [[3, 'unavailable']]);
});
