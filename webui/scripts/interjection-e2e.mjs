// Messages sent into a running turn, in the production page. Synthetic events only.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const id = 'interjections', held = 'held-elsewhere';
const meta = { id, name: 'Interjections', working_dir: '/fixture', project_hash: 'fixture', created_at: 1700000000000, updated_at: 1700000004000, message_count: 4 };
const other = { ...meta, id: held, name: 'Held elsewhere', activity: 'open', opens_in_place: false };
const T = 1700000000000;
let call = 0;
const step = (count, said, at) => Array.from({ length: count }, (_, n) => {
  const tool = `t${++call}`;
  return [{ role: 'assistant', content: n === 0 ? said : '', created_at: at, tool_calls: [{ id: tool, name: 'bash', arguments: '{"command":"true"}' }] },
    { role: 'tool', content: 'ok', tool_result: { call_id: tool, success: true, summary: 'ok' } }];
}).flat();
const ask = (content, turn, at) => ({ role: 'user', content, turn_id: turn, source_seq: ++call * 10, created_at: at });
// One turn of 11 min 47 s, spoken into three times, between two plain ones.
const history = [
  ask('ASK_BEFORE', 1, T - 60_000), { role: 'assistant', content: 'ANSWER_BEFORE', created_at: T - 50_000 },
  ask('ASK_OPEN', 2, T), ...step(19, 'SAID_FIRST', T + 100_000),
  ask('ASK_TWO', 2, T + 100_000), ...step(53, 'SAID_BETWEEN', T + 400_000),
  ask('ASK_THREE', 2, T + 400_000), ask('ASK_FOUR', 2, T + 401_000), ...step(15, '', T + 707_000),
  { role: 'assistant', content: 'ANSWER_ALL', created_at: T + 707_000 },
  ask('ASK_AFTER', 3, T + 800_000), { role: 'assistant', content: 'ANSWER_AFTER', created_at: T + 805_000 },
];
const folded = ['ASK_BEFORE', 'ANSWER_BEFORE', 'ASK_OPEN', 'Done in 11m47s', 'SAID_FIRST', 'ASK_TWO', 'ASK_THREE', 'ASK_FOUR', 'ANSWER_ALL', 'ASK_AFTER', 'ANSWER_AFTER'];
const clients = new Set();
const snapshot = () => ({ type: 'snapshot', session_id: id, session_name: meta.name, project_hash: 'fixture', working_dir: '/fixture', provider: 'fixture', model: 'fixture', mode: 'build', messages: history });
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname;
  const json = data => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(data)); };
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
    res.write(`data: ${JSON.stringify(snapshot())}\n\ndata: {"type":"state","running":false}\n\n`);
    clients.add(res); req.on('close', () => clients.delete(res)); return;
  }
  if (path.startsWith('/sessions/resolve/')) return json(path.endsWith(held) ? other : meta);
  if (path === `/projects/fixture/sessions/${id}`) return json({ ...meta, messages: history });
  if (path === `/projects/fixture/sessions/${held}`) return json({ ...other, messages: history });
  if (path.endsWith('/activity')) return json({ activity: path.includes(held) ? 'open' : null, opens_in_place: false });
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/config') return json({ providers: [], notifications: { enabled: false } });
  if (path === '/models') return json([{ name: 'fixture', model: 'fixture', provider: 'fixture', effort_levels: [] }]);
  if (path.endsWith('/transcript')) return json({ session_id: id, turns: [] });
  if (path === '/live/mode') return json({ mode: 'build' });
  if (path === '/live/switch_session') return json({ ok: true, session_id: id });
  if (path === '/sessions' || path === '/projects/fixture/sessions') return json([meta, other]);
  if (path === '/chat/active' || path === '/projects' || path === '/skills' || path.startsWith('/workbench/')) return json([]);
  try {
    const file = resolve(root, path === '/' ? 'index.html' : '.' + path);
    if (!file.split('\\').join('/').startsWith(root.split('\\').join('/') + '/')) throw Error('path');
    res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream');
    res.end(await readFile(file));
  } catch { res.writeHead(404); res.end(); }
});
await new Promise(done => server.listen(0, '127.0.0.1', done));
const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const emit = event => { for (const client of clients) client.write(`data: ${JSON.stringify(event)}\n\n`); };
const errors = [];
// What the conversation shows, from top to bottom: words, and the rows of turns.
const shownIn = page => page.locator('.messages-container').last().evaluate(root => {
  const found = [];
  const walk = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
  for (let node = walk.nextNode(); node; node = walk.nextNode()) {
    if (node.nodeType === 1 && node.matches('.turn-process-toggle')) found.push(node.innerText.replace(/\s+/g, ' ').trim());
    else if (node.nodeType === 3 && /^(ASK|SAID|ANSWER|LIVE)_\w+$/.test(node.data.trim())) found.push(node.data.trim());
  }
  return found;
});
try {
  for (const viewport of [{ width: 1290, height: 1000 }, { width: 390, height: 800 }]) {
    const page = await browser.newPage({ viewport });
    page.setDefaultTimeout(10_000);
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => { localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
    await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=${id}`);
    await page.getByText('ANSWER_AFTER', { exact: true }).waitFor();
    const shown = () => shownIn(page);
    assert.deepEqual(await shown(), folded);
    assert.equal(await page.locator('.timeline-message .msg-copy-btn').count(), 3, 'one footer for each turn');
    if (viewport.width > 1000) await page.screenshot({ path: '/tmp/atomcode-interjection.png' });

    // All of the process is behind the one row, what was said in between with it.
    const row = page.locator('.turn-process-toggle');
    await row.click();
    assert.equal(await row.count(), 1);
    assert.equal(await row.getAttribute('aria-expanded'), 'true');
    await row.click();
    await page.getByText('ASK_BEFORE', { exact: true }).waitFor();
    assert.deepEqual(await shown(), folded);
    const down = page.locator('.jump-to-bottom-slot button');
    if (await down.count()) await down.click();

    for (let n = 0; n < 200 && !clients.size; n++) await page.waitForTimeout(20);
    assert.equal(clients.size, 1, 'the page follows the live session');
    // Live: the terminal opens a turn, and speaks into it twice.
    emit({ type: 'user', text: 'LIVE_OPEN' }); emit({ type: 'state', running: true });
    const work = (name, said) => {
      if (said) emit({ type: 'text', content: said });
      emit({ type: 'tool_start', id: name, name: 'bash', arguments: '{"command":"true"}' });
      emit({ type: 'tool_result', id: name, name: 'bash', output: 'ok', success: true, duration_ms: 1 });
    };
    work('l1', 'LIVE_SAID'); work('l2');
    emit({ type: 'user', text: 'LIVE_TWO' }); work('l3', 'LIVE_BETWEEN');
    emit({ type: 'user', text: 'LIVE_THREE' }); work('l4');
    await page.getByText('LIVE_THREE', { exact: true }).waitFor();
    const live = async () => { const all = await shown(); return all.slice(all.indexOf('LIVE_OPEN')); };
    await page.locator('.turn-process-toggle').last().filter({ hasText: /4 steps/ }).waitFor();
    const running = await live();
    assert.match(running[1], /^Working\b.*4 steps$/);
    assert.deepEqual([running[0], ...running.slice(2)], ['LIVE_OPEN', 'LIVE_SAID', 'LIVE_TWO', 'LIVE_BETWEEN', 'LIVE_THREE'], 'nothing is put away while it runs');
    emit({ type: 'text', content: 'LIVE_ANSWER' });
    await page.getByText('LIVE_ANSWER', { exact: true }).waitFor();
    emit({ type: 'state', running: false, stop_reason: 'stopped' });
    await page.getByText('LIVE_BETWEEN', { exact: true }).waitFor({ state: 'detached' });
    const done = await live();
    assert.match(done[1], /^Done/);
    assert.deepEqual([done[0], ...done.slice(2)], ['LIVE_OPEN', 'LIVE_SAID', 'LIVE_TWO', 'LIVE_THREE', 'LIVE_ANSWER']);

    // One that the turn ended without is answered by the next.
    emit({ type: 'user', text: 'LIVE_NEXT' }); emit({ type: 'state', running: true }); work('l5');
    emit({ type: 'user', text: 'LIVE_LATE' });
    await page.getByText('LIVE_LATE', { exact: true }).waitFor();
    emit({ type: 'state', running: false, stop_reason: 'stopped' }); emit({ type: 'state', running: true }); work('l6');
    emit({ type: 'text', content: 'LIVE_REPLY' });
    await page.getByText('LIVE_REPLY', { exact: true }).waitFor();
    emit({ type: 'state', running: false, stop_reason: 'stopped' });
    await page.locator('.btn-stop:visible').waitFor({ state: 'detached' });
    const late = (await live()).slice(done.length);
    assert.deepEqual([late[0], late[2], late[4]], ['LIVE_NEXT', 'LIVE_LATE', 'LIVE_REPLY'], JSON.stringify(late));
    assert.equal(late.length, 5, 'each of the two turns has its row');
    await page.close();
  }

  // The same conversation, only watched here.
  const page = await browser.newPage({ viewport: { width: 1290, height: 1000 } });
  page.setDefaultTimeout(10_000);
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => { localStorage.setItem('atomcode.sidebar.view.v1', 'flat'); localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
  await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=${id}`);
  await page.getByText('ANSWER_AFTER', { exact: true }).waitFor();
  await page.locator('.session-item-main').filter({ hasText: other.name }).click();
  await page.locator('.message-input').waitFor({ state: 'detached' });
  await page.getByText('ANSWER_AFTER', { exact: true }).waitFor();
  assert.deepEqual(await shownIn(page), folded);
  assert.deepEqual(errors, []);
  console.log('ok');
} finally { await browser.close(); server.close(); server.closeAllConnections(); }
