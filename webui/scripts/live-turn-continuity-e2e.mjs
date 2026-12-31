// What a synchronized page shows of a turn when the person moves around while it
// runs, when a turn starts by itself, when a message beats the history, and when
// a message is stopped before the model had it.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { extname, resolve } from 'node:path';
import { e2eLaunch } from './e2e-launch.mjs';

const root = resolve(import.meta.dirname, '../dist');
const meta = (id, name) => ({ id, name, working_dir: '/fixture', project_hash: 'fixture', created_at: 1700000000, updated_at: 1700000001, message_count: 2 });
const A = meta('session-a', 'Alpha'), B = meta('session-b', 'Beta');
const pause = ms => new Promise(done => setTimeout(done, ms));

// One daemon per scenario. Like the real one, a joining page gets the committed
// conversation and then the running turn from its first event.
async function daemon({ terminal, refuse, history }) {
  const clients = new Map();
  const replay = [];
  const state = { live: 0, resolving: null, reading: null, historyFails: false, chat: null, submitted: [], messages: [], switchDelay: 0 };
  const stored = id => history ?? [{ role: 'user', content: 'Question ' + id }, { role: 'assistant', content: 'Answer ' + id }];
  const send = (res, event) => res.write('data: ' + JSON.stringify(event) + '\n\n');
  const server = createServer(async (req, res) => {
    const url = new URL(req.url, 'http://localhost'), path = url.pathname;
    const json = (value, status = 200) => { res.statusCode = status; res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(value)); };
    const body = async () => { let text = ''; for await (const chunk of req) text += chunk; return text ? JSON.parse(text) : {}; };
    if (path === '/live') {
      const id = url.searchParams.get('session_id') || A.id;
      state.live += 1;
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
      send(res, { type: 'snapshot', session_id: id, session_name: id, project_hash: 'fixture', working_dir: '/fixture',
        provider: 'fixture', model: 'fixture', mode: 'build', terminal, messages: stored(id) });
      if (id === A.id) for (const event of replay) send(res, event);
      const set = clients.get(id) ?? new Set();
      clients.set(id, set.add(res));
      req.on('close', () => set.delete(res));
      return;
    }
    if (path === '/live/switch_session') {
      const { session_id: id } = await body();
      if (id === B.id) await pause(state.switchDelay);
      return json(id === B.id && refuse ? refuse : { ok: true, session_id: id, forked_from: null, moved_from: null });
    }
    if (path === '/live/message') {
      const sent = await body();
      state.messages.push(sent);
      emit({ type: 'user', text: sent.message, client_input_id: sent.client_input_id, turn_id: 9 }, { type: 'state', running: true });
      return json({ accepted: true, disposition: 'started', generation: 1, turn_id: 9 });
    }
    if (path === '/chat') {
      state.submitted.push(await body());
      res.writeHead(200, { 'Content-Type': 'text/event-stream' });
      state.chat = event => event ? send(res, event) : res.end();
      return send(res, { type: 'turn_started' });
    }
    if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
    if (path === '/config') return json({ providers: [], notifications: { enabled: false } });
    if (path === '/models') return json([{ name: 'fixture', model: 'fixture', provider: 'fixture', effort_levels: [] }]);
    if (path.startsWith('/sessions/resolve/')) {
      await state.resolving;
      return json(path.endsWith(B.id) ? B : A);
    }
    if (path.endsWith('/transcript')) return json({ session_id: A.id, turns: [] });
    if (path.startsWith('/projects/fixture/sessions/')) {
      if (state.historyFails) return json({ error: 'fixture' }, 500);
      await state.reading;
      const id = path.split('/').pop();
      return json({ ...(id === B.id ? B : A), messages: stored(id) });
    }
    if (path === '/sessions' || path === '/projects/fixture/sessions') return json([A, B]);
    if (path === '/live/mode') return json({ mode: 'build' });
    if (path === '/live/session') return json({ success: true, session_id: A.id });
    if (path === '/projects' || path === '/skills' || path === '/chat/active' || path.startsWith('/workbench/')) return json([]);
    try {
      const file = resolve(root, path === '/' ? 'index.html' : '.' + path);
      res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream');
      res.end(await readFile(file));
    } catch { res.writeHead(404); res.end(); }
  });
  await new Promise(done => server.listen(0, '127.0.0.1', done));
  const emit = (...events) => {
    for (const event of events) {
      replay.push(event);
      if (event.type === 'state' && !event.running) replay.length = 0;
      for (const res of clients.get(A.id) ?? []) send(res, event);
    }
  };
  const sendTo = (id, event) => { for (const res of clients.get(id) ?? []) send(res, event); };
  return { state, emit, sendTo, base: `http://127.0.0.1:${server.address().port}`,
    close: () => { server.closeAllConnections(); server.close(); } };
}

const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
async function scenario(name, options, run, width = 1200) {
  if (process.env.ONLY && !`${name} ${width}`.includes(process.env.ONLY)) return;
  const fixture = await daemon(options);
  const page = await browser.newPage({ viewport: { width, height: 900 } });
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => { localStorage.setItem('atomcode.sidebar.view.v1', 'flat'); localStorage.setItem('atomcode.lang', 'en'); });
  const timeline = () => page.locator('.timeline-inner').innerText();
  const shown = text => page.locator('.timeline-inner').getByText(text, { exact: false }).first().waitFor();
  const open = async id => {
    if (width < 600) await page.locator('.mobile-menu-btn').click();
    await page.locator('.session-item-main').filter({ hasText: id }).click();
  };
  try {
    await run({ ...fixture, page, timeline, shown, open });
    assert.deepEqual(errors, []);
    console.log('ok', name, width);
  } catch (error) {
    console.log('FAILED', name, width, JSON.stringify(await timeline().catch(() => '')));
    throw error;
  } finally { await page.close(); fixture.close(); }
}

// The turn's text so far, what came while the other session was on screen, and
// what follows: all of it, once and in order.
const whole = async ({ emit, timeline, shown }) => {
  await shown('three');
  emit({ type: 'text', content: 'FINAL ANSWER' }, { type: 'state', running: false, stop_reason: 'stopped', stats: { duration_ms: 1000 } });
  await shown('FINAL ANSWER');
  const text = await timeline();
  assert.equal(text.split('Live question').length, 2, text);
  assert.match(text, /Answer session-a[\s\S]*Live question[\s\S]*one two three FINAL ANSWER/);
};
// A message stopped while a hook was judging it is in nobody's conversation: its
// words are back with whoever wrote them, and there is no turn to continue.
const takenBack = async ({ page, timeline }, text, mine) => {
  const box = page.locator('.message-input');
  await page.waitForFunction(gone => !document.querySelector('.timeline-inner').innerText.includes(gone), text);
  await pause(300);
  assert.equal(await box.inputValue(), mine);
  await box.fill('');
  await pause(200);
  assert.equal(await page.getByRole('button', { name: 'Continue previous task' }).count(), 0, 'nothing to continue');
  const left = await timeline();
  assert.match(left, /Answer session-a/);
  assert.doesNotMatch(left, /stopped/i);
};
const running = [{ type: 'user', text: 'Live question', turn_id: 5 }, { type: 'state', running: true }, { type: 'text', content: 'one ' }];

try {
  await Promise.all([1200, 390].flatMap(width => [
    scenario('refused switch', { terminal: 'here', refuse: { ok: false, active_turn: true, error: 'ActiveTurn' } }, async ctx => {
      const { page, base, emit, shown, open, state } = ctx;
      await page.goto(`${base}/?sync=1&session=${A.id}`);
      await shown('Answer session-a');
      emit(...running);
      await shown('one');
      state.switchDelay = 500;
      await open('Beta');
      await pause(200);
      emit({ type: 'text', content: 'two ' });
      const notice = page.locator('.session-switch-notice');
      await notice.getByRole('button', { name: 'Retry switch', exact: true }).waitFor();
      await shown('one two');
      emit({ type: 'text', content: 'three ' });
      await whole(ctx);
    }, width),
    scenario('terminal leaves and comes back', { terminal: 'here' }, async ctx => {
      const { page, base, shown, state, sendTo } = ctx;
      await page.goto(`${base}/?sync=1&session=${A.id}`);
      await shown('Answer session-a');
      for (const [from, to] of [[A, B], [B, A]]) {
        sendTo(from.id, { type: 'session_switched', session_id: to.id });
        await shown('Answer ' + to.id);
      }
      await page.locator('.message-input').fill('Still here');
      await page.waitForFunction(() => !document.querySelector('.btn-send').disabled);
      await page.locator('.message-input').press('Enter');
      await shown('Still here');
      assert.deepEqual(state.messages.map(sent => [sent.message, sent.session_id]), [['Still here', A.id]]);
    }, width),
    scenario('stopped before the model had it', { terminal: 'here' }, async ctx => {
      const { page, base, shown, state, emit } = ctx;
      const box = page.locator('.message-input');
      const stopped = { type: 'state', running: false, stop_reason: 'cancelled', stats: { duration_ms: 100, turn_id: 9 } };
      await page.goto(`${base}/?sync=1&session=${A.id}`);
      await shown('Answer session-a');
      await box.fill('Judge me');
      await box.press('Enter');
      await shown('Judge me');
      await box.fill('begun meanwhile');
      const id = state.messages[0].client_input_id;
      emit({ type: 'queue_withdrawn', client_input_id: id, text: 'Judge me', images: [] }, stopped);
      await takenBack(ctx, 'Judge me', 'Judge me\nbegun meanwhile');
      // The same, sent from another page: not ours to have back.
      emit({ type: 'user', text: 'From a peer', client_input_id: 'peer-1', turn_id: 10 }, { type: 'state', running: true });
      await shown('From a peer');
      emit({ type: 'queue_withdrawn', client_input_id: 'peer-1', text: 'From a peer', images: [] }, stopped);
      await takenBack(ctx, 'From a peer', '');
      // One the model did have still says it was stopped, and can go on.
      await box.fill('Let in');
      await box.press('Enter');
      await shown('Let in');
      emit(stopped);
      await page.getByRole('button', { name: 'Continue previous task' }).waitFor();
      await shown('Let in');
    }, width),
    scenario('stopped before the model had it, not shared', {}, async ctx => {
      const { page, base, shown, state } = ctx;
      const box = page.locator('.message-input');
      await page.goto(`${base}/?session=${A.id}`);
      await shown('Answer session-a');
      await box.fill('Judge me');
      await box.press('Enter');
      await shown('Judge me');
      while (!state.chat) await pause(20);
      state.chat({ type: 'input_withdrawn' });
      state.chat({ type: 'done', tokens: 0, tool_calls: 0, session_id: A.id, stop_reason: 'cancelled', stats: { duration_ms: 100, turn_id: 9 } });
      state.chat({ type: 'stopped' });
      state.chat();
      await takenBack(ctx, 'Judge me', 'Judge me');
    }, width),
    scenario('click straight back', { terminal: 'beside' }, async ctx => {
      const { page, base, emit, shown, open, state } = ctx;
      await page.goto(`${base}/?sync=1&session=${A.id}`);
      await shown('Answer session-a');
      emit(...running);
      await shown('one');
      state.switchDelay = 900;
      await open('Beta');
      await pause(200);
      emit({ type: 'text', content: 'two ' });
      await open('Alpha');
      await shown('one two');
      emit({ type: 'text', content: 'three ' });
      await whole(ctx);
      assert.equal(state.live, 2, 'one reconnection is enough');
    }, width),
    scenario('refused switch while idle', { terminal: 'here', refuse: { ok: false, active_turn: true, error: 'ActiveTurn' } }, async ctx => {
      const { page, base, shown, open, state } = ctx;
      await page.goto(`${base}/?sync=1&session=${A.id}`);
      await shown('Answer session-a');
      await open('Beta');
      await page.locator('.session-switch-notice').getByRole('button', { name: 'Retry switch', exact: true }).waitFor();
      await shown('Answer session-a');
      await pause(500);
      assert.equal(state.live, 1, 'nothing was missed, nothing to fetch again');
    }, width),
    // Stored replies of older sessions carry no time.
    ...[undefined, 1700000060000].map(time => scenario('turn that starts by itself, history ' + (time ? 'with' : 'without') + ' times', {
      terminal: 'here', history: [{ role: 'user', content: 'Build it', created_at: 1700000000000 },
        { role: 'assistant', content: 'Looking first.', tool_calls: [{ id: 'c1', name: 'bash', arguments: '{"command":"make"}' }], created_at: time },
        { role: 'tool', content: 'started', tool_result: { call_id: 'c1', success: true, summary: 'started' }, created_at: time },
        { role: 'assistant', content: 'FIRST ANSWER in full.', created_at: time }],
    }, async ctx => {
      const { page, base, emit, shown, timeline } = ctx;
      await page.goto(`${base}/?sync=1&session=${A.id}`);
      await shown('FIRST ANSWER in full.');
      emit({ type: 'state', running: true }, { type: 'tool_start', id: 'c2', name: 'bash', arguments: '{"command":"tail log"}' },
        { type: 'tool_result', id: 'c2', name: 'bash', output: 'ok', success: true, duration_ms: 1 }, { type: 'text', content: 'The build passed.' });
      await shown('The build passed.');
      assert.equal(await page.getByText('FIRST ANSWER in full.', { exact: true }).count(), 1, 'while it runs');
      emit({ type: 'state', running: false, stop_reason: 'stopped', stats: { duration_ms: 4000 } });
      await shown('Done in 4s');
      await page.getByText('FIRST ANSWER in full.', { exact: true }).waitFor();
      const text = await timeline();
      assert.equal(text.match(/Done/g).length, 2, 'each turn has its own line: ' + text);
      assert.match(text, /FIRST ANSWER in full\.[\s\S]*Done in 4s[\s\S]*The build passed\./);
      if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/self-started-${time ? 'timed' : 'untimed'}-${width}.png` });
    }, width)),
    scenario('sent before the history was read', { terminal: undefined }, async ctx => {
      const { page, base, state, shown, timeline } = ctx;
      const identity = Promise.withResolvers();
      const history = Promise.withResolvers();
      state.resolving = identity.promise;
      state.reading = history.promise;
      await page.goto(`${base}/?session=${A.id}`);
      const box = page.locator('.message-input');
      await box.fill('New question');
      await box.press('Enter');
      assert.equal(await box.inputValue(), 'New question', 'keep the draft until its session is known');
      assert.equal(await page.locator('.btn-send').isDisabled(), true);
      assert.equal(state.submitted.length, 0);
      identity.resolve();
      await page.waitForFunction(() => document.querySelector('.btn-send:enabled'));
      assert.equal(await box.inputValue(), 'New question');
      const accepted = page.waitForResponse(response => response.url() === base + '/chat');
      await box.press('Enter');
      await accepted;
      assert.deepEqual(state.submitted.map(request => request.session_id), [A.id]);
      await shown('New question');
      state.chat({ type: 'text', content: 'new ' });
      await shown('new');
      assert.doesNotMatch(await timeline(), /Question session-a/, 'the history is not here yet');
      history.resolve();
      await shown('Answer session-a');
      state.chat({ type: 'text', content: 'answer' });
      state.chat({ type: 'done', tokens: 1, tool_calls: 0, session_id: A.id, stop_reason: 'stopped' });
      state.chat();
      await shown('new answer');
      const text = await timeline();
      assert.match(text, /Question session-a[\s\S]*Answer session-a[\s\S]*New question[\s\S]*new answer/);
      assert.equal(text.split('New question').length, 2, 'one question');
      assert.equal(text.split('new answer').length, 2, 'one reply');
      if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/early-send-${width}.png` });
    }, width),
    scenario('sent after the history could not be read', { terminal: undefined }, async ctx => {
      const { page, base, state, shown, timeline } = ctx;
      state.historyFails = true;
      await page.goto(`${base}/?session=${A.id}`);
      const retry = page.locator('.initial-history-error button');
      await retry.waitFor();
      const box = page.locator('.message-input');
      await box.fill('New question');
      await page.waitForFunction(() => { const send = document.querySelector('.btn-send'); return send && !send.disabled; });
      await box.press('Enter');
      while (!state.chat) await pause(20);
      state.chat({ type: 'text', content: 'new answer' });
      state.chat({ type: 'done', tokens: 1, tool_calls: 0, session_id: A.id, stop_reason: 'stopped' });
      state.chat();
      await shown('new answer');
      state.historyFails = false;
      await retry.click();
      await shown('Answer session-a');
      assert.match(await timeline(), /Question session-a[\s\S]*Answer session-a[\s\S]*New question[\s\S]*new answer/);
      assert.equal(await retry.count(), 0);
    }, width),
  ]));
  console.log('A turn stays whole while the person moves around, starts by itself, or outruns the history');
} finally { await browser.close(); }
