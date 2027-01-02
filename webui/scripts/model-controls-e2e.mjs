import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile, mkdir } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const dist = resolve(import.meta.dirname, '../dist');
const catalog = JSON.parse(await readFile(resolve(import.meta.dirname, '../../data/model-cards.json'), 'utf8'));
const session = { id: 'card-fixture', name: 'Model card fixture', working_dir: '/fixture', project_hash: 'fixture', message_count: 0, created_at: 1700000000, updated_at: 1700000001 };
const models = [
  { provider: 'glm', model: 'glm-5.3-flash-provider-qualified-preview-2026-11-16', model_card_id: 'glm-5-3-flash', context_window: 12345, supports_vision: true, is_default: true, effort_applicable: true, reasoning_effort: 'low', effort_levels: ['low', 'high'] },
  { provider: 'unlisted', model: 'lumen-alpha', model_card_id: null, model_card_status: 'no_public_data', context_window: 9876, supports_vision: null, effort_levels: [] },
  { provider: 'six', model: 'minimax-m3.1-flash', model_card_id: null, context_window: 9876, supports_vision: false, effort_applicable: true, reasoning_effort: 'medium', effort_levels: ['low','medium','high','xhigh','max'] },
];
let catalogueRequests = 0;
let writes = 0;
let fail = false;
let running = false;
const effortWrites = [];
const streams = new Set();
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname.replace(/^\/(webui|api)\//, '/');
  const json = value => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(value)); };
  if (!['GET', 'HEAD'].includes(req.method)) writes++;
  if (path === '/live/switch_session') return json({ok:true,session_id:session.id});
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    res.write(`data: ${JSON.stringify({ type: 'snapshot', session_id: session.id, working_dir: '/fixture', project_hash: 'fixture', provider: 'glm', model: 'glm-5.3-flash-provider-qualified-preview-2026-11-16', mode: 'build', messages: [] })}\n\n`);
    res.write('data: {"type":"state","running":false}\n\n');
    streams.add(res); req.on('close', () => streams.delete(res)); return;
  }
  if (path === '/model-cards') { catalogueRequests++; if (fail) {res.writeHead(503);res.end();return;} return json(catalog); }
  if (path === '/live/reasoning_effort') {
    let raw = ''; for await (const chunk of req) raw += chunk;
    const body = JSON.parse(raw); effortWrites.push(body);
    if (fail) { res.statusCode = 409; return json({ error: 'busy', active_turn: true }); }
    const model = models.find(model => model.provider === body.provider);
    const previous = model.reasoning_effort;
    model.reasoning_effort = body.reasoning_effort;
    if (running) {
      for (const stream of streams) stream.write(`data: ${JSON.stringify({
        type: 'reasoning_effort', provider: body.provider, effort: body.reasoning_effort,
        applicable: true, transition: { previous, next_turn: false },
      })}\n\n`);
    }
    return json({ ok: true });
  }
  if (path === '/live/provider') return json({ok:true});
  if (path.startsWith('/model-profiles/') && path.endsWith('/default')) return json({ ok: true, config: {} });
  if (path === '/models') return json(models);
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/config') return json({ providers: [], notifications: { enabled: false } });
  if (path === '/live/mode') return json({ mode: 'build' });
  if (path === '/live/session') return json({ success: true, session_id: session.id });
  if (path.includes('/sessions/resolve/')) return json(session);
  if (path === '/projects/fixture/sessions/' + session.id) return json({ ...session, messages: [] });
  if (path === '/sessions' || path === '/projects/fixture/sessions') return json([session]);
  if (path === '/chat/active' || path === '/skills' || path === '/projects') return json([]);
  try {
    const file = resolve(dist, path === '/' ? 'index.html' : '.' + path);
    if (!file.split('\\').join('/').startsWith(dist.split('\\').join('/') + '/')) throw new Error('path');
    const bytes = await readFile(file);
    res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream');
    res.end(bytes);
  } catch { res.writeHead(404); res.end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const base = `http://127.0.0.1:${server.address().port}`;
const browser = await e2eLaunch({ executablePath: process.env.MODEL_CARDS_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const errors = [];
try {
  const relayOnly = process.argv.includes('--relay-only');
  for (const width of relayOnly ? [] : [1440, 390, 320]) {
    const mobile = width <= 600;
    models[0].reasoning_effort = 'low';
    const context = await browser.newContext({ viewport: { width, height: mobile ? 844 : 1000 }, hasTouch: mobile });
    await context.addInitScript(mobile => { localStorage.setItem('atomcode.lang', mobile ? 'zh' : 'en'); localStorage.setItem('atomcode.theme', 'light'); }, mobile);
    const page = await context.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(base + '/?sync=1&session=' + session.id);
    const trigger = page.locator('.unified-model-selector .model-selector-trigger');
    const openSelector = async () => {
      if (!await trigger.isVisible()) await page.locator('textarea.message-input').focus();
      await trigger.click();
    };
    await page.waitForFunction(() => document.querySelector('.model-effort-summary')?.textContent === 'Low');
    assert.equal(await page.locator('.effort-selector').count(), 0);
    await openSelector();
    const slider = page.getByRole('slider');
    await slider.waitFor();
    assert.equal(await slider.getAttribute('max'), '2', 'only default and declared low/high are offered');
    await slider.focus();
    await Promise.all([page.waitForResponse(r => r.url().endsWith('/live/reasoning_effort')), slider.press('End')]);
    await page.waitForFunction(() => { const el = document.querySelector('input[type=range]'); return el && el.getAttribute('aria-busy') !== 'true'; });
    await page.waitForFunction(() => document.querySelector('.model-effort-summary')?.textContent === 'High');
    assert.deepEqual(effortWrites.at(-1), { provider: 'glm', reasoning_effort: 'high' });
    fail = true;
    await Promise.all([page.waitForResponse(r => r.url().endsWith('/live/reasoning_effort')), slider.press('Home')]);
    await page.waitForFunction(() => document.querySelector('.model-effort-summary')?.textContent === 'High');
    await page.waitForFunction(() => document.querySelector('input[type=range]')?.getAttribute('aria-busy') !== 'true');
    if (!await slider.count()) await openSelector();
    await slider.waitFor();
    assert.equal(await slider.getAttribute('aria-valuetext'), 'High', 'failed write restores the confirmed value');
    fail = false;
    await mkdir('/tmp/atomcode-model-controls', { recursive: true });
    await page.screenshot({path: `/tmp/atomcode-model-controls/${mobile ? `mobile-${width}` : 'desktop'}.png`});
    const box = await page.locator('.model-menu').boundingBox();
    assert.ok((await page.locator('.model-effort-panel').boundingBox()).height <= 140, 'the effort section stays compact');
    assert.deepEqual(await page.locator('.model-effort-stops button').allTextContents(), [mobile ? '默认' : 'Default','Low','High']);
    const viewport = page.viewportSize();
    assert.ok(box.x >= 0 && box.x + box.width <= viewport.width && box.y >= 0 && box.y + box.height <= viewport.height, 'panel fits viewport');
    const anchor = await trigger.boundingBox();
    assert.ok(box.y + box.height <= anchor.y && anchor.y-box.y-box.height<=14, 'card sits directly above the entry');
    const aligned = Math.max(12,Math.min(anchor.x+anchor.width-box.width,viewport.width-box.width-12));
    assert.ok(Math.abs(box.x-aligned)<2,'card ends with its trigger unless the viewport edge clamps it: '+JSON.stringify({box,anchor,aligned,style:await page.locator('.model-menu').getAttribute('style'),wrapper:await page.locator('.unified-model-selector').boundingBox()}));
    await page.locator('.model-effort-stops button').filter({hasText:'Low'}).click();
    await page.waitForFunction(()=>document.querySelector('.model-effort-summary')?.textContent==='Low');
    assert.equal(effortWrites.at(-1).reasoning_effort,'low','clicking a labeled stop changes effort');
    await page.locator('.model-effort-stops button').first().click();
    await page.waitForFunction(() => !document.querySelector('.model-effort-summary'));
    assert.equal(effortWrites.at(-1).reasoning_effort, null);
    const label = page.locator('.unified-model-selector .model-selector-label');
    assert.equal(await label.evaluate(el => getComputedStyle(el).textOverflow), 'ellipsis');
    const longTrigger = await trigger.boundingBox();
    // A phone gives the model a row of its own.
    assert.ok(longTrigger.width <= (mobile ? width - 24 : 221), 'the long model name respects the trigger width cap: ' + JSON.stringify(longTrigger));
    assert.ok(await label.evaluate(el => el.scrollWidth > el.clientWidth), 'the long model name is truncated');
    assert.match(await trigger.getAttribute('title'), /glm-5.3-flash-provider-qualified-preview/);
    if (mobile) assert.ok((await trigger.boundingBox()).height >= 44, 'mobile touch target stays accessible');
    assert.match(await page.locator('.model-item.active').textContent(), /glm-5.3-flash-provider-qualified-preview-2026-11-16/);
    await page.locator('.model-effort-stops button').filter({hasText:'Low'}).click();
    await page.waitForFunction(() => document.querySelector('.model-effort-summary')?.textContent === 'Low');

    await page.locator('.model-card-info').first().waitFor();
    assert.equal(await page.locator('.model-choice-check').count(), 1);
    await page.locator('.model-item').filter({hasText:'lumen-alpha'}).click();
    await page.locator('.model-menu').waitFor({state:'detached'});
    await page.waitForFunction(()=>document.querySelector('.unified-model-selector .model-selector-label')?.textContent==='lumen-alpha');
    if (!await trigger.isVisible()) await page.locator('textarea.message-input').focus();
    const shortTrigger = await trigger.boundingBox();
    if (!mobile) assert.ok(shortTrigger.width + 1 < longTrigger.width, `a short model name shrinks the trigger at ${width}px (${shortTrigger.width}px vs ${longTrigger.width}px)`);
    assert.ok(await label.evaluate(el => el.scrollWidth <= el.clientWidth + 1), 'the short model name fits');
    await openSelector();
    await page.locator('.model-choice-list').waitFor();
    assert.equal(await slider.count(),0,'a model without adjustable effort has no effort section');
    await page.locator('.model-item').filter({hasText:'glm-5.3-flash'}).click();
    await slider.waitFor();
    assert.equal(await page.locator('.model-choice-list').count(),1,'the menu stays open to set the effort of the model just picked');
    await page.locator('.model-item').filter({hasText:'minimax-m3.1-flash'}).click();
    await slider.waitFor();
    assert.deepEqual(await page.locator('.model-effort-stops button').allTextContents(),[mobile?'默认':'Default','Low','Medium','High','xHigh','Max']);
    await page.locator('.model-effort-stops button').filter({hasText:/^Medium$/}).click();
    await page.waitForFunction(()=>document.querySelector('input[type=range]')?.getAttribute('aria-busy')!=='true');
    assert.equal(effortWrites.at(-1).provider,'six','labeled stops target the newly selected provider');
    assert.ok(await page.locator('.model-effort-stops button').evaluateAll(buttons=>buttons.every(button=>{const range=document.createRange();range.selectNodeContents(button);return range.getBoundingClientRect().height<20;})), 'all six labels fit on one line');
    await page.screenshot({path:`/tmp/atomcode-model-controls/six-levels-${width}.png`});
    if(mobile) {
      for(const size of [{width,height:440},{width:844,height:390}]) {
        await page.setViewportSize(size); await page.waitForTimeout(100);
        const panel=await page.locator('.model-menu').boundingBox();
        assert.ok(panel.x>=0 && panel.x+panel.width<=size.width && panel.y>=0 && panel.y+panel.height<=size.height,'card stays visible after keyboard-sized shrink or landscape rotation');
      }
      await page.setViewportSize({width,height:844});
    }
    await page.locator('.model-item').filter({hasText:'glm-5.3-flash'}).click();
    await slider.waitFor();
    await page.waitForFunction(()=>document.querySelector('.unified-model-selector .model-selector-label')?.textContent.startsWith('glm-5.3-flash'));
    await page.keyboard.press('Escape');
    assert.equal(await page.locator('.model-choice-list').count(), 0);
    assert.ok(await trigger.evaluate(el => el === document.activeElement));
    // Capability updates remove the slider.
    models[0].effort_applicable = false;
    await page.waitForFunction(() => !document.querySelector('.model-effort-summary'));
    await openSelector();
    await page.locator('.model-choice-list').waitFor();
    assert.equal(await slider.count(), 0);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    models[0].effort_applicable = true;
    await page.keyboard.press('Escape');
    models[0].effort_levels = ['minimal', 'low', 'high'];
    await page.locator('.model-choice-list').waitFor({state:'detached'});
    await page.waitForFunction(() => !!document.querySelector('.model-effort-summary'));
    await openSelector();
    await slider.waitFor();
    assert.equal(await slider.getAttribute('max'), '3');
    await slider.focus();
    await Promise.all([page.waitForResponse(r => r.url().endsWith('/live/reasoning_effort')), slider.press('Home')]);
    await page.waitForFunction(() => document.querySelector('input[type=range]')?.getAttribute('aria-busy') !== 'true');
    if (!await slider.count()) { await openSelector(); await slider.waitFor(); }
    await slider.press('ArrowRight');
    await page.waitForFunction(() => document.querySelector('.model-effort-summary')?.textContent === 'minimal');
    assert.equal(effortWrites.at(-1).reasoning_effort, 'minimal', 'new server-declared levels preserve their order');
    if (!mobile) {
      running = true;
      for (const stream of streams) stream.write('data: {"type":"state","running":true}\n\n');
      await page.locator('.input-box.is-running').waitFor();
      if (!await slider.count()) { await openSelector(); await slider.waitFor(); }
      await page.locator('.model-effort-stops button').filter({hasText: /^High$/}).click();
      await page.getByText('Reasoning effort minimal → high from the next model request', { exact: true }).waitFor();
      assert.equal(await page.locator('.model-next-turn-badge').count(), 0);
      running = false;
    }
    models[0].effort_levels = ['low', 'high'];
    await context.close();
  }
  models[0].reasoning_effort = 'low'; // the widths above left their own choice
  const remote = await browser.newPage({ serviceWorkers: 'block' });
  remote.setDefaultTimeout(6000);
  remote.on('pageerror', error => errors.push(error.message));
  await remote.addInitScript(() => localStorage.setItem('atomcode.lang', 'en'));
  let attempts = 0, rejection = 'daemon_offline', recover = true;
  await remote.route('**/api/live/provider', route => {
    attempts++;
    if (recover && attempts > 1) return route.continue();
    return route.fulfill({ status: 503, json: { error: { code: rejection } } });
  });
  await remote.goto(base + '/webui/?sync=1&session=' + session.id + '#relay=' + 'a'.repeat(32) + '&token=' + 'b'.repeat(32));
  await remote.waitForFunction(() => document.querySelector('.model-effort-summary')?.textContent === 'Low');
  const remoteLabel = remote.locator('.unified-model-selector .model-selector-label');
  const choose = async text => {
    if (!await remote.locator('.model-choice-list').count()) await remote.locator('.unified-model-selector .model-selector-trigger').click();
    await remote.locator('.model-item').filter({hasText:text}).click();
  };
  await Promise.all([remote.waitForResponse(r => r.url().endsWith('/live/provider') && r.ok()), choose('lumen-alpha')]);
  assert.equal(attempts, 2);
  recover = false;
  attempts = 0;
  await choose('glm-5.3-flash');
  await remote.getByText(/Relay unavailable. Model unchanged/).waitFor();
  assert.equal(attempts, 3);
  assert.match(await remoteLabel.innerText(), /lumen-alpha/);
  assert.doesNotMatch(await remote.locator('body').innerText(), /Relay tunnel offline/);
  rejection = 'unknown';
  attempts = 0;
  await choose('glm-5.3-flash');
  await remote.getByText(/Could not confirm the model/).waitFor();
  assert.equal(attempts, 1);
  // Two selections fail in succession. The later rollback must never
  // resurrect the earlier selection, even during the first retry delay.
  rejection = 'daemon_busy';
  await Promise.all([remote.waitForResponse(r => r.url().endsWith('/live/provider')), choose('glm-5.3-flash')]);
  await choose('minimax-m3.1-flash');
  await remote.getByText(/Relay unavailable. Model unchanged/).waitFor();
  assert.match(await remoteLabel.innerText(), /lumen-alpha/);
  await remote.close();
  assert.deepEqual(errors, []);
  console.log('Relay model selection: transient rejection, rollback and ambiguous failure passed');
  if (!relayOnly) console.log('unified model/effort: declared levels, save, rollback, keyboard, capability, desktop/mobile passed');
} finally {
  await browser.close();
  for (const stream of streams) stream.end();
  await new Promise(resolve => server.close(resolve));
}
