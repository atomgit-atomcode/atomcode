// What config.toml asked for and did not get is said across the top of the page.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';

const dist = resolve(import.meta.dirname, '../dist');
const LINE = '[lsp.servers.rs] 里没有 retry_atempts 这个选项，已忽略，是不是想写 retry_attempts？';
let warnings = [];
let unreadable = null;
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname;
  const json = (value, status = 200) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    res.write('data: {"type":"state","running":false}\n\n');
    return;
  }
  if (path === '/config' || path === '/config/reload') {
    if (unreadable) return json({ success: false, error: unreadable }, 500);
    return json({ providers: [], notifications: { enabled: false }, config_warnings: warnings });
  }
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/live/mode') return json({ mode: 'build' });
  if (['/models', '/sessions', '/projects', '/skills', '/chat/active'].includes(path) || path.endsWith('/sessions')) return json([]);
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
try {
  for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
    const phone = viewport.width < 768;
    const context = await browser.newContext({ viewport });
    await context.addInitScript(() => localStorage.setItem('atomcode.lang', 'zh'));
    const page = await context.newPage();
    page.on('pageerror', error => errors.push(error.message));
    const notice = page.locator('.config-notice');
    const open = async () => { await page.goto(base); await page.locator('textarea').first().waitFor(); await page.waitForTimeout(200); };
    const shot = async name => { if (process.env.CONFIG_NOTICE_SHOTS) await page.screenshot({ path: `${process.env.CONFIG_NOTICE_SHOTS}/${name}-${viewport.width}.png` }); };

    warnings = []; unreadable = null;
    await open();
    assert.equal(await notice.count(), 0, 'nothing to say, nothing said');

    warnings = [LINE, '已忽略 [providers.x]：missing field `type`'];
    await open();
    await notice.waitFor();
    assert.match(await notice.innerText(), /config\.toml 中有些配置没有生效/);
    assert.deepEqual(await notice.locator('li').allInnerTexts(), warnings);
    assert.equal(await notice.getAttribute('role'), 'status', 'a screen reader is not interrupted');
    const bar = await notice.boundingBox();
    const app = await page.locator('.app').evaluate(node => Number.parseFloat(getComputedStyle(node).paddingTop));
    assert.ok(app >= Math.floor(bar.height), 'the page makes room for it');
    await shot('ignored');

    await notice.locator('.notice-close').click();
    assert.equal(await notice.count(), 0);
    await open();
    assert.equal(await notice.count(), 0, 'closed ones are not said on every load');
    warnings = [LINE];
    await open();
    assert.deepEqual(await notice.locator('li').allInnerTexts(), warnings, 'a change is');
    warnings = [];
    const composer = page.locator('textarea').first();
    await composer.fill('/reload');
    await composer.press('Enter'); // completes the command
    await composer.press('Enter');
    await notice.waitFor({ state: 'detached', timeout: 5000 });

    warnings = Array.from({ length: 40 }, (_, i) => `[lsp.servers.x${i}] ${LINE}`);
    await open();
    assert.ok((await notice.boundingBox()).height < viewport.height * 0.4, 'many do not cover the page');
    if (phone) assert.ok(await page.locator('textarea').first().isVisible());

    unreadable = '加载配置失败：解析配置失败：/fixture/config.toml: invalid type';
    await open();
    assert.equal((await notice.innerText()).trim(), unreadable);
    assert.equal(await notice.getAttribute('role'), 'alert');
    await shot('unreadable');
    await notice.locator('.notice-close').click();
    await open();
    assert.equal(await notice.count(), 1, 'there is no model until it is fixed');
    await context.close();
  }
  assert.deepEqual(errors, []);
  console.log('config notice ok');
} finally {
  await browser.close();
  server.closeAllConnections();
  server.close();
}
