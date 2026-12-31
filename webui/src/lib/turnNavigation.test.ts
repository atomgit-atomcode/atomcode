import test from 'node:test';
import assert from 'node:assert/strict';
import { deriveTurnNavigation, mergeTurnNavigation, navigationSummary, navigationTime, replyOpening, turnWindow, turnAtReadingLine } from './turnNavigation.ts';
const message = (role: string, text = '', extra = {}) => ({ role, parts: [{ kind: 'text', text }], ...extra });
test('maps user anchors exactly, including identical prompts and transparent notices/tools', () => {
  const rows = deriveTurnNavigation([message('assistant', 'orphan'), message('user', 'repeat'),
    message('assistant', 'First'), message('system', 'notice'),
    { role: 'assistant', parts: [{ kind: 'tool' }] }, message('assistant', 'second'),
    message('user', 'repeat'), message('assistant', 'next')]);
  assert.deepEqual(rows.map(r => [r.messageIndex, r.endIndex, r.user, r.assistant]),
    [[1, 5, 'repeat', 'second'], [6, 7, 'repeat', 'next']]);
  assert.notEqual(rows[0].key, rows[1].key);
});
test('preserves retained provenance and pending/image-only user nodes without inventing text', () => {
  const rows = deriveTurnNavigation([message('user', 'old', { retainedHistory: true }),
    message('user', '', { pendingSteerId: 's', images: [{}] })], new Set(['s']));
  assert.equal(rows[0].retained, true);
  assert.equal(rows[1].pending, true);
  assert.equal(rows[1].user, '');
  assert.equal(deriveTurnNavigation([message('user', 'applied', { pendingSteerId: 's' })])[0].pending, false,
    'an acknowledged or withdrawn steer must not stay pending');
});
test('streamed summaries grow; snapshots, rewind and session replacement rebuild anchor indexes', () => {
  const before = [message('user', 'a'), message('assistant', 'hel')];
  assert.equal(deriveTurnNavigation(before)[0].assistant, 'hel');
  assert.equal(deriveTurnNavigation([before[0], message('assistant', 'hello')])[0].assistant, 'hello');
  assert.deepEqual(deriveTurnNavigation(before.slice(0, 1)).map(r => r.endIndex), [0]);
  assert.deepEqual(deriveTurnNavigation([]), []);
  assert.equal(deriveTurnNavigation([message('user', 'new')])[0].messageIndex, 0);
});
test('summaries are bounded and whitespace normalized', () => {
  assert.equal(navigationSummary(' a\n b\t c '), 'a b c');
  assert.equal(navigationSummary('123456', 3), '123…');
  assert.ok(deriveTurnNavigation([message('user', 'x'.repeat(10000))])[0].user.length <= 161);
});
test('a turn is previewed by its last reply, as text, line by line', () => {
  const said = (...parts: { kind: string; text?: string }[]) => deriveTurnNavigation([message('user', 'q'), { role: 'assistant', parts }])[0].assistant;
  assert.equal(said({ kind: 'text', text: 'Let me look.' }, { kind: 'tool' }, { kind: 'text', text: '## Done\n\n**v1** is `out`' }), 'Done\nv1 is out');
  assert.equal(said({ kind: 'text', text: 'Let me look.' }, { kind: 'tool' }, { kind: 'text', text: ' \n' }), 'Let me look.');
  assert.equal(replyOpening('a\n```sh\n---\nb\n- c\nd'), 'a\nb\n- c…', 'more follows');
  assert.equal(replyOpening(''), '');
});
test('the time of a prompt carries its date on another day', () => {
  const at = new Date(2026, 11, 29, 9, 5).getTime();
  assert.equal(navigationTime(at, new Date(2026, 11, 29, 23, 59).getTime()), '09:05');
  assert.equal(navigationTime(at, new Date(2026, 11, 30, 0, 0).getTime()), '12-29 09:05');
  assert.equal(navigationTime(undefined), '');
  assert.equal(navigationTime(0), '');
});
test('rail windows stay bounded for thousands of turns and include the last item', () => {
  assert.deepEqual(turnWindow(0, 0, 300, 24), { start: 0, end: 0 });
  const range = turnWindow(10000, 5000 * 24, 300, 24);
  assert.ok(range.end - range.start < 30);
  assert.ok(range.start <= 5000 && range.end > 5000);
  assert.equal(turnWindow(10000, 10000 * 24 - 300, 300, 24).end, 10000);
});
test('reading position is located with logarithmic anchor measurements', () => {
  let calls = 0;
  assert.equal(turnAtReadingLine(10000, i => { calls++; return i * 100; }, 543210), 5432);
  assert.ok(calls < 20);
  assert.equal(turnAtReadingLine(2, i => i * 100, -20), 0);
});

test('smooth jumps hold follow off until arrival, including archived record loading', async () => {
  const { createTurnNavigationIntent } = await import('./turnNavigation.ts');
  const intent = createTurnNavigationIntent();
  const viewport = { scrollTop: 900, scrollHeight: 1500, clientHeight: 600 };
  assert.equal(intent.onScroll(viewport), null);
  intent.jumpTo(Infinity);
  assert.equal(intent.onScroll(viewport), false, 'archive is loading while still at bottom');
  intent.jumpTo(100);
  assert.equal(intent.onScroll(viewport), false, 'first animation frame is still near bottom');
  viewport.scrollTop = 100;
  assert.equal(intent.onScroll(viewport), null, 'ordinary scroll resumes at the target');
});
test('returning to bottom keeps following through content growth; gestures and session resets win', async () => {
  const { createTurnNavigationIntent } = await import('./turnNavigation.ts');
  const intent = createTurnNavigationIntent();
  const viewport = { scrollTop: 100, scrollHeight: 1500, clientHeight: 600 };
  intent.followBottom();
  assert.equal(intent.onScroll(viewport), true);
  viewport.scrollHeight += 500;
  assert.equal(intent.onScroll(viewport), true);
  viewport.scrollTop = 1400;
  assert.equal(intent.onScroll(viewport), true);
  assert.equal(intent.onScroll(viewport), null);
  intent.followBottom(); intent.interact();
  assert.equal(intent.onScroll(viewport), null);
  intent.jumpTo(Infinity); intent.interact();
  assert.equal(intent.onScroll(viewport), null);
});
test('a small upward scroll releases the held follow instead of swallowing it', async () => {
  const { createTurnNavigationIntent } = await import('./turnNavigation.ts');
  const intent = createTurnNavigationIntent();
  const viewport = { scrollTop: 800, scrollHeight: 1500, clientHeight: 600 };
  intent.followBottom();
  assert.equal(intent.onScroll(viewport), true, 'a held follow reports following');
  viewport.scrollTop = 775; // 25px up: the reproduction of the swallowed gesture
  assert.equal(intent.onScroll(viewport), false, 'a real upward gesture outranks the held follow');
  viewport.scrollHeight += 28; // the stream grows the content, as a live turn does
  assert.equal(intent.onScroll(viewport), null, 'and it stays released while reading');
});

test('unified navigation uses timestamps, retains undone history and adds unfinished live turns', async () => {
  const { mergeTurnNavigation } = await import('./turnNavigation.ts');
  const items = deriveTurnNavigation([message('user', 'repeat', { ts: 1000, retainedHistory: true }),
    message('user', 'repeat', { ts: 2000 }), message('assistant', 'answer'), message('user', 'new', { ts: 3000 })]);
  const records = [{ turn_id: 1, user: 'repeat', started_at: 1000, undone: false },
    { turn_id: 2, user: 'repeat', started_at: 2000, undone: false },
    { turn_id: 3, user: 'undone', started_at: 2500, undone: true }];
  assert.deepEqual(mergeTurnNavigation(records, items).map(e => [e.record?.turn_id ?? null, e.live]),
    [[1, -1], [2, 1], [3, -1], [null, 2]]);
});

test('server turn IDs merge completed live turns despite clock differences and repeated prompts', async () => {
  const { mergeTurnNavigation } = await import('./turnNavigation.ts');
  const items = deriveTurnNavigation([
    message('user', '你好', { ts: 10_000, turnId: 1 }),
    message('assistant', 'first reply'),
    message('user', '你好', { ts: 11_000, turnId: 2 }),
    message('assistant', 'second reply'),
    message('user', '你好', { ts: 12_000 }),
  ]);
  const records = [
    { turn_id: 1, user: '你好', started_at: 11_000, undone: false },
    { turn_id: 2, user: '你好', started_at: 12_000, undone: false },
  ];
  assert.deepEqual(mergeTurnNavigation(records, items).map(e => [e.record?.turn_id ?? null, e.live]),
    [[1, 0], [2, 1], [null, 2]]);
});

test('a historical timestamp cannot claim a live prompt identified as a different turn', async () => {
  const { mergeTurnNavigation } = await import('./turnNavigation.ts');
  const items = deriveTurnNavigation([message('user', 'repeat', { ts: 1000, turnId: 2 })]);
  const records = [{ turn_id: 1, user: 'repeat', started_at: 1000, undone: false }];
  assert.deepEqual(mergeTurnNavigation(records, items).map(e => [e.record?.turn_id ?? null, e.live]),
    [[1, -1], [null, 0]]);
});

test('unified navigation never maps repeated or truncated legacy previews onto the wrong current message', async () => {
  const { mergeTurnNavigation } = await import('./turnNavigation.ts');
  const items = deriveTurnNavigation([message('user', 'repeat')]);
  const records = [1, 2].map(turn_id => ({ turn_id, user: 'repeat', undone: false }));
  assert.deepEqual(mergeTurnNavigation(records, items).map(e => e.live), [-1, -1, 0]);
  assert.deepEqual(mergeTurnNavigation([{ ...records[0], user_truncated: true }], items).map(e => e.live), [-1, 0]);
});

test('unmatched older live prompts stay chronological instead of becoming the final navigation item', async () => {
  const { mergeTurnNavigation } = await import('./turnNavigation.ts');
  const items = deriveTurnNavigation([
    message('user', 'approval dialog', { ts: 1000 }),
    message('user', 'hello', { ts: 3000 }),
    message('user', 'hello', { ts: 4000 }),
  ]);
  const records = [
    { turn_id: 1, user: 'earlier', started_at: 500, undone: false },
    { turn_id: 17, user: 'hello', started_at: 3000, undone: false },
    { turn_id: 18, user: 'hello', started_at: 4000, undone: false },
  ];
  const entries = mergeTurnNavigation(records, items);
  assert.deepEqual(entries.map(e => [e.record?.turn_id ?? null, e.live]),
    [[1, -1], [null, 0], [17, 1], [18, 2]]);
  assert.equal(entries.at(-1)?.live, items.length - 1);
});

test('a finished previous turn cannot keep the highlight across the gap before a visible prompt', async () => {
  const { turnAtReadingSpan } = await import('./turnNavigation.ts');
  const spans = [{ index: 12, bottom: 110 }, { index: 13, bottom: 900 }];
  assert.equal(turnAtReadingSpan(spans, 140), 13);
  assert.equal(turnAtReadingSpan(spans, 90), 12, 'still reading the previous reply');
  assert.equal(turnAtReadingSpan(spans, 1000), 13);
  assert.equal(turnAtReadingSpan([], 140), null);
});

test('messages sent into a running turn are listed once, after the one that started it', () => {
  const user = (text: string, ts: number, turnId: number) => ({ role: 'user', ts, turnId, parts: [{ kind: 'text', text }] });
  const records = [{ turn_id: 7, user: 'start', started_at: 1000, undone: false }, { turn_id: 8, user: 'next', started_at: 9000, undone: false }];
  const listed = (messages: ReturnType<typeof user>[]) =>
    mergeTurnNavigation(records, deriveTurnNavigation(messages)).map(entry => [entry.record?.turn_id ?? null, entry.live]);
  const expected = [[7, 0], [null, 1], [null, 2], [8, 3]];
  assert.deepEqual(listed([user('start', 1000, 7), user('more', 3000, 7), user('start', 5000, 7), user('next', 9000, 8)]), expected);
  // Kept without a time for each, and typed here with the clock of the browser.
  assert.deepEqual(listed([user('start', 1000, 7), user('more', 1000, 7), user('other', 1000, 7), user('next', 9000, 8)]), expected);
  assert.deepEqual(listed([user('start', 1003, 7), user('more', 3001, 7), user('other', 5002, 7), user('next', 9004, 8)]), expected);
});

test('a message typed in the terminal while the page was open is listed once', () => {
  const at = 1_700_000_000_000;
  const sent = (text: string, ts: number, joinsTurn = false) => ({ role: 'user', ts, joinsTurn, parts: [{ kind: 'text', text }] });
  const record = (turn_id: number, user: string, started_at: number) => ({ turn_id, user, started_at, undone: false });
  const items = deriveTurnNavigation([sent('go on', at + 40), sent('stuck?', at + 9_000, true), sent('go on', at + 60_030)]);
  const listed = (records: ReturnType<typeof record>[]) => mergeTurnNavigation(records, items).map(entry => [entry.record?.turn_id ?? null, entry.live]);
  assert.deepEqual(listed([record(1, 'go on', at), record(2, 'go on', at + 60_000)]), [[1, 0], [null, 1], [2, 2]]);
  // The record of an earlier turn with the same words is another turn.
  assert.deepEqual(listed([record(1, 'go on', at - 60_000)]), [[1, -1], [null, 0], [null, 1], [null, 2]]);
});
