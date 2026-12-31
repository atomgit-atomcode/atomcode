// Real WebUI, synthetic host: never submits a prompt or changes a user session.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const id = 'skills-fixture';
let failSkills = false;
let submissions = 0;
let pluginInstance = 'first';
const calls = [];
const skill = { name: 'atomcode-smoke-test:atomcode-smoke-test', description: '24 sequential smoke steps' };
const meta = { id, name: 'Context summary', working_dir: '/fixture', project_hash: 'fixture', created_at: 1700000000, updated_at: 1700000001, message_count: 2 };
const messages = [{ role: 'user', content: 'Check the resource boundary' }, { role: 'assistant', content: 'The resource read boundary is ready.' }];
const clients = new Set();
let baseline = 3;
const snapshot = () => ({ type: 'snapshot', session_id: id, session_name: meta.name, project_hash: 'fixture', working_dir: '/fixture', provider: 'fixture', model: 'fixture', mode: 'build', summary_count: baseline, messages });
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname;
  const json = value => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(value)); };
  if (path === '/live/switch_session') return json({ok:true,session_id:meta.id});
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
    res.write(`data: ${JSON.stringify(snapshot())}\n\n`);
    res.write('data: {"type":"state","running":false}\n\n');
    clients.add(res); req.on('close', () => clients.delete(res)); return;
  }
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/config') return json({ providers: [], notifications: { enabled: false } });
  if (path === '/models') return json([{ name: 'fixture', model: 'fixture', provider: 'fixture', effort_levels: [] }]);
  if (path.startsWith('/sessions/resolve/')) return json(meta);
  if (path === '/projects/fixture/sessions/' + id) return json({ ...meta, messages, summary_count: baseline });
  if (path.endsWith('/transcript')) return json({ session_id: id, turns: [] });
  if (path === '/live/mode') return json({ mode: 'build' });
  if (path === '/live/session') return json({ success: true, session_id: id });
  if (path === '/chat/active') return json([]);
  if (path === '/sessions' || path === '/projects/fixture/sessions') return json([meta]);
  if (path === '/skills') { if (failSkills) { res.statusCode = 503; return json({ error: 'Skill fixture unavailable' }); } return json([skill]); }
  if (path === '/live/plugin-commands') {
    if (req.method === 'GET') return json([{name:'clock-test', description:'Plugin clock', instance:pluginInstance}]);
    let body = '';
    for await (const chunk of req) body += chunk;
    const call = JSON.parse(body);
    calls.push(call);
    if (call.instance !== pluginInstance) { res.statusCode = 409; return json({error:'Plugin command was replaced'}); }
    return json({text:'Clock command completed'});
  }
  if (path === '/chat' || path === '/live/message') { submissions++; return json({}); }
  if (path === '/projects') return json([]);
  try {
    const file = resolve(root, path === '/' ? 'index.html' : '.' + path);
    if (!file.split('\\').join('/').startsWith(root.split('\\').join('/') + '/')) throw new Error('path');
    const data = await readFile(file);
    res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream'); res.end(data);
  } catch { res.writeHead(404); res.end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const browser = await e2eLaunch({ executablePath: process.env.SKILLS_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const errors = [];
try {
  for (const width of [1200, 390]) {
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => { localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
    await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=${id}`);
    const input = page.locator('.message-input');
    pluginInstance = 'first';
    await input.fill('/clock');
    await page.locator('.slash-row').filter({hasText:'Plugin clock'}).click();
    pluginInstance = 'second';
    await input.fill('/clock-test  exact input');
    await input.press('Enter');
    await page.getByText(/Plugin command was replaced/).first().waitFor();
    assert.deepEqual(calls.at(-1), {session_id:id, name:'clock-test', instance:'first', interactive:false, args:'  exact input'});
    await input.fill('/clock');
    await page.locator('.slash-row').filter({hasText:'Plugin clock'}).waitFor();
    await input.press('Enter');
    await input.press('Enter');
    await page.getByText('Clock command completed', {exact:true}).waitFor();
    assert.equal(calls.at(-1).instance, 'second');
    // A bare slash offers the common commands, not the skills; the keyboard
    // reaches the last one in view, and that one opens its page.
    await input.fill('/');
    await page.locator('.slash-row').filter({ hasText: 'Code review' }).waitFor();
    assert.equal(await page.locator('.slash-row').filter({ hasText: skill.name }).count(), 0);
    const rows = await page.locator('.slash-row').count();
    for (let i = 1; i < rows; i++) await input.press('ArrowDown');
    await page.waitForFunction(() => {
      const menu = document.querySelector('.slash-popover')?.getBoundingClientRect();
      const active = document.querySelector('.slash-row.active')?.getBoundingClientRect();
      return menu && active && active.top >= menu.top && active.bottom <= menu.bottom;
    });
    await page.locator('.slash-row').filter({ hasText: '/skills' }).click();
    await page.locator('.skill-row').filter({ hasText: 'atomcode-smoke-test' }).click();
    await page.waitForFunction(value => document.querySelector('.message-input').value === value, `/${skill.name} `);
    await input.fill('/skills atom');
    const row = page.locator('.slash-row').filter({ hasText: skill.name });
    await row.waitFor();
    assert.equal(await page.locator('.slash-row').count(), 1);
    await input.press('ArrowDown');
    await input.press('Enter');
    assert.equal(await input.inputValue(), `/${skill.name} `);
    await input.fill(`/${skill.name}`);
    assert.equal(await input.inputValue(), `/${skill.name}`);
    await row.waitFor();
    await row.click();
    assert.equal(await input.inputValue(), `/${skill.name} `);
    // A failed refresh keeps usable cached rows, but identifies them as cached.
    await input.fill('close menu');
    await page.locator('.slash-popover').waitFor({ state: 'hidden' });
    failSkills = true;
    await input.fill('/skills atom');
    const retry = page.getByRole('button', { name: /Refresh failed/ });
    await retry.waitFor();
    assert((await retry.textContent()).includes('Skill fixture unavailable'));
    await row.waitFor();
    failSkills = false;
    await retry.click();
    await retry.waitFor({ state: 'hidden' });
    await row.waitFor();
    await page.screenshot({ path: `/tmp/atomcode-skills-${width}.png`, fullPage: true });
    await page.close();
  }
  // A new browser context has no stale cache: the first failure must still be retryable.
  const firstLoad = await browser.newPage();
  firstLoad.on('pageerror', error => errors.push(error.message));
  await firstLoad.addInitScript(() => { localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
  failSkills = true;
  await firstLoad.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=${id}`);
  await firstLoad.locator('.message-input').fill('/skills atom');
  const firstRetry = firstLoad.getByRole('button', { name: /Could not load skills/ });
  await firstRetry.waitFor();
  failSkills = false;
  const recovered = firstLoad.locator('.slash-row').filter({ hasText: skill.name });
  try { await firstRetry.click({ timeout: 2000 }); }
  catch (error) {
    // Project initialization can itself invalidate and reload the shared list.
    // If that request already recovered, the disappearing retry is expected.
    if (!(await recovered.isVisible())) throw error;
  }
  await recovered.waitFor();
  await firstLoad.close();
  assert.equal(submissions, 0, 'completion must not submit a chat');
  assert.deepEqual(errors, []);
  console.log('Passed: /skills query, long plugin names, keyboard/mouse completion, cached refresh failure and retry at 1200/390px.');
} finally {
  await browser.close(); for (const client of clients) client.end(); await new Promise(resolve => server.close(resolve));
}
