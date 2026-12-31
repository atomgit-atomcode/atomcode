// Results nobody has looked at are marked in the sidebar, and a task cut off
// when the service went away is offered again: go on, leave it, or later.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';

const dist = resolve(import.meta.dirname, '../dist');
const session = (id, name, more = {}) => ({ id, name, working_dir: '/fixture', project_hash: 'fixture', created_at: 1700000000, updated_at: 1700000001, message_count: 2, ...more });
let sessions = [];
let interrupted = [];
let closeStatus = 204;
const reads = [], closed = [], chats = [];
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname;
  const json = (value, status = 200) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
  const body = async () => { let text = ''; for await (const chunk of req) text += chunk; return text && JSON.parse(text); };
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    res.write('data: {"type":"state","running":false}\n\n');
    return;
  }
  if (path === '/sessions/interrupted') return json(interrupted);
  if (path.endsWith('/interrupted/close')) {
    closed.push(path.split('/')[4]);
    if (closeStatus !== 204) return json('in use', closeStatus);
    interrupted = interrupted.filter(item => item.id !== path.split('/')[4]);
    res.writeHead(204); return res.end();
  }
  if (path.endsWith('/unread')) {
    const id = path.split('/')[4]; const { unread } = await body();
    reads.push([id, unread]); sessions = sessions.map(item => item.id === id ? { ...item, unread: unread || undefined } : item);
    res.writeHead(204); return res.end();
  }
  if (path === '/chat' && req.method === 'POST') {
    const sent = await body(); chats.push([sent.session_id, sent.message]);
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    res.write('data: {"type":"text","content":"going on"}\n\n');
    return res.end(`data: ${JSON.stringify({ type: 'done', tokens: {}, tool_calls: [], session_id: sent.session_id, stop_reason: 'stopped' })}\n\n`);
  }
  if (path === '/config') return json({ providers: [], notifications: { enabled: false } });
  if (path === '/models') return json([{ name: 'fixture', model: 'fixture', provider: 'fixture', effort_levels: [] }]);
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/live/mode') return json({ mode: 'build' });
  if (path === '/sessions' || path === '/projects/fixture/sessions') return json(sessions);
  if (path.startsWith('/sessions/resolve/')) return json(sessions.find(item => item.id === path.split('/').pop()) ?? sessions[0]);
  if (path.endsWith('/activity')) return json({ activity: null, opens_in_place: false });
  if (path.endsWith('/transcript')) return json({ turns: [] });
  const one = path.match(/^\/projects\/fixture\/sessions\/([^/]+)$/);
  if (one) return json({ ...sessions.find(item => item.id === one[1]), messages: [
    { role: 'user', content: `asked in ${one[1]}`, created_at: 1700000000000 }, { role: 'assistant', content: `answer in ${one[1]}`, created_at: 1700000001000 }] });
  if (['/projects', '/skills', '/chat/active'].includes(path)) return json([]);
  try {
    const file = resolve(dist, path === '/' ? 'index.html' : '.' + path);
    const bytes = await readFile(file);
    res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream');
    res.end(bytes);
  } catch { res.writeHead(404); res.end(); }
});
await new Promise(done => server.listen(0, '127.0.0.1', done));
const base = `http://127.0.0.1:${server.address().port}`;
const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER, headless: true });
const errors = [];
const until = async (what, done) => { for (let i = 0; i < 100; i++) { if (await done()) return; await new Promise(next => setTimeout(next, 50)); } assert.fail(what); };
try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  await context.addInitScript(() => { localStorage.setItem('atomcode.lang', 'zh'); localStorage.setItem('atomcode.sidebar.view.v1', 'flat'); localStorage.setItem('atomcode.onboarding.done', '1'); });
  const page = await context.newPage();
  page.on('pageerror', error => errors.push(error.message));
  const row = name => page.locator('.session-item', { hasText: name });
  const dot = name => row(name).locator('.session-unread-dot');
  const notice = page.locator('.interrupted-sessions');
  const open = async () => { await page.goto(base); await page.locator('.session-item').first().waitFor(); await page.waitForTimeout(300); };

  sessions = [session('seen', 'Seen work'), session('new', 'New result', { unread: true }), session('cut', 'Cut off work')];
  await open();
  assert.equal(await notice.count(), 0, 'nothing was cut off, nothing is asked');
  assert.equal(await dot('New result').getAttribute('aria-label'), '有新结果');
  assert.equal(await dot('Seen work').count(), 0);

  // Opening it is looking at it.
  await row('New result').click();
  await until('the open session is reported as read', () => reads.length === 1);
  assert.deepEqual(reads, [['new', false]]);
  await until('the dot is gone', async () => await dot('New result').count() === 0);

  // A person can put the mark back on one that is not open, and not on the open one.
  await row('Seen work').hover(); await row('Seen work').locator('.session-item-kebab').click();
  await page.getByText('标为未读').click();
  await dot('Seen work').waitFor();
  assert.deepEqual(reads.at(-1), ['seen', true]);
  await row('New result').hover(); await row('New result').locator('.session-item-kebab').click();
  await page.locator('.item-menu-row').first().waitFor();
  assert.equal(await page.getByText(/标为(未|已)读/).count(), 0);
  await page.keyboard.press('Escape');

  // Cut-off work: later keeps it, a refusal keeps it, leaving it settles it.
  interrupted = [
    { project_hash: 'fixture', id: 'cut', name: 'Cut off work', working_dir: '/fixture', at: 1700000001000, unanswered: false },
    { project_hash: 'fixture', id: 'seen', name: '', working_dir: '/fixture', at: 1700000000000, unanswered: false },
  ];
  await open(); await notice.waitFor();
  assert.match(await notice.innerText(), /有 2 个任务没做完/);
  await notice.getByRole('button', { name: '以后再说' }).click();
  assert.equal(await notice.count(), 0);
  await open(); await notice.waitFor();
  assert.deepEqual(closed, []); assert.deepEqual(chats, []);

  closeStatus = 409;
  await notice.getByRole('button', { name: /^不继续：/ }).last().click();
  await until('the refusal came back', () => closed.length === 1);
  await page.waitForTimeout(200);
  assert.equal(await notice.locator('li').count(), 2, 'a task that could not be settled stays');
  closeStatus = 204;
  await notice.getByRole('button', { name: /^不继续：/ }).last().click();
  await until('one is left', async () => await notice.locator('li').count() === 1);
  if (process.env.ATTENTION_SHOT) await page.screenshot({ path: process.env.ATTENTION_SHOT });

  // Going on opens that session and says so to it, once.
  await notice.getByRole('button', { name: '继续：Cut off work', exact: true }).click();
  await until('the session was told to go on', () => chats.length > 0);
  await page.waitForTimeout(500);
  assert.equal(chats.length, 1);
  assert.equal(chats[0][0], 'cut');
  assert.match(chats[0][1], /从上次中断的地方继续/);
  assert.equal(await notice.count(), 0);
  await page.getByText('going on').waitFor();
  assert.equal(await page.getByText('answer in cut').count(), 1, 'the conversation it goes on with is on the page');
  // Watched to its end: read at once, not when the list next says it was not.
  await until('the watched turn is reported as read', () => reads.some(([id, unread]) => id === 'cut' && !unread));
  assert.ok(await row('Cut off work').evaluate(node => node.classList.contains('active')));
  assert.deepEqual(errors, []);
  console.log('session attention: ok');
} finally {
  await browser.close(); server.closeAllConnections(); server.close();
}
