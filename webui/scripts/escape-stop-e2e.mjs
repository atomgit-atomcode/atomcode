// Escape stops the running turn, unless a menu, a dialog or an input method
// needs the key. Real page, synthetic daemon.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { e2eLaunch } from './e2e-launch.mjs';
import { startFixture } from './visual-fixture.mjs';

// A reply that never ends by itself; `/chat/stop` ends it.
let open; let stops = 0;
const chat = createServer((req, res) => {
  res.setHeader('Access-Control-Allow-Origin', '*'); res.setHeader('Access-Control-Allow-Headers', '*');
  if (req.method === 'OPTIONS') return res.end();
  res.writeHead(200, { 'Content-Type': 'text/event-stream' });
  res.write('data: {"type":"turn_started"}\n\ndata: {"type":"text","content":"Working on it"}\n\n');
  open = res;
});
await new Promise(done => chat.listen(0, '127.0.0.1', done));
const browser = await e2eLaunch({ headless: true });
const fixture = await startFixture({});
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 760 } });
  page.setDefaultTimeout(8000);
  await page.addInitScript(port => {
    localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1');
    const real = window.fetch;
    window.fetch = (input, init) => new URL(input.url ?? input, location.href).pathname === '/chat'
      ? real(`http://127.0.0.1:${port}/`, { method: 'POST', signal: init?.signal }) : real(input, init);
  }, chat.address().port);
  await page.route('**/chat/stop', route => {
    stops++;
    open?.end('data: {"type":"done","tokens":0,"tool_calls":0,"session_id":"s1","stop_reason":"cancelled"}\n\n');
    return route.fulfill({ json: { stopped: true, success: true } });
  });
  await page.goto(fixture.url);
  const input = page.locator('.message-input'); await input.waitFor();
  const start = async () => { await input.fill('Go'); await input.press('Enter'); await page.locator('.btn-stop').waitFor(); await page.getByText('Working on it').last().waitFor(); };
  const stopped = async n => { await page.locator('.btn-stop').waitFor({ state: 'detached' }); assert.equal(stops, n); };
  const escape = async () => { await page.keyboard.press('Escape'); await page.waitForTimeout(250); };

  await start();
  assert.match(await page.locator('.input-hint').innerText(), /Esc/);
  await input.press('/'); await page.locator('.slash-popover').waitFor(); await escape();
  assert.equal(stops, 0, 'closing the command menu keeps the turn');
  await input.fill('draft'); await page.locator('.attach-btn').click(); await page.locator('.attach-popover').waitFor(); await escape();
  assert.equal(stops, 0, 'closing a menu keeps the turn');
  await input.dispatchEvent('keydown', { key: 'Escape', keyCode: 229, isComposing: true });
  assert.equal(stops, 0, 'an input method keeps its Escape');
  await input.focus(); await escape(); await stopped(1);
  assert.equal(await input.inputValue(), 'draft', 'the draft survives');

  await start();
  await page.evaluate(() => document.activeElement?.blur()); await escape(); await stopped(2);
  await input.focus(); await escape();
  assert.equal(stops, 2, 'nothing to stop when idle');
  console.log('Escape stops the turn, menus and input methods keep theirs');
} finally { await browser.close(); await fixture.close?.(); chat.closeAllConnections(); chat.close(); }
