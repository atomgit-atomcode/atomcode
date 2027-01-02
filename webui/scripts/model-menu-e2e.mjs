// The composer's model menu: search, groups by provider, arrow keys, effort in
// the same menu, `/model`, and what the page offers when no model is set up.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { mkdir, readFile } from 'node:fs/promises';
import { extname, resolve } from 'node:path';
import assert from 'node:assert/strict';

const dist = resolve(import.meta.dirname, '../dist');
const shots = process.env.MODEL_MENU_SHOTS;
if (shots) await mkdir(shots, { recursive: true });
const session = { id: 'menu-fixture', name: 'Model menu', working_dir: '/fixture', project_hash: 'fixture', message_count: 0, created_at: 1700000000, updated_at: 1700000001 };
const row = (provider, model, account, account_label, more = {}) => ({
  provider, model, account, account_label, provider_type: 'openai', is_default: false, context_window: 128000,
  supports_vision: false, effort_applicable: false, reasoning_effort: null, effort_levels: [], ...more,
});
const effort = { effort_applicable: true, reasoning_effort: 'low', effort_levels: ['low', 'high'] };
const full = () => [
  row('deepseek-v4-pro', 'deepseek-v4-pro', 'deepseek', 'DeepSeek', { ...effort, context_window: 1000000 }),
  row('gw-deepseek-v4-pro', 'deepseek-v4-pro', 'gateway', '公司网关'),
  row('gw-glm-5', 'glm-5', 'gateway', '公司网关', { is_default: true, supports_vision: true }),
  row('gw-glm-5-air', 'glm-5-air', 'gateway', '公司网关', { display_name: '日常小模型' }),
  ...Array.from({ length: 24 }, (_, i) => row(`gw-m${i}`, `vendor/some-model-${i}`, 'gateway', '公司网关')),
];
let models = full();
let switched = [];
let sent = [];
let logins = 0;
let unreadable = false;
const config = () => ({
  path: '/fixture/config.toml', providers: [], provider_presets: [], reasoning_levels: [], notifications: { enabled: false },
  provider_accounts: [
    { id: 'answers', label: 'Answers', provider: 'openai', type: 'openai', has_api_key: true, model_ids: [], legacy: false, managed: false, probeable: true },
    { id: 'refuses', label: 'Refuses', provider: 'openai', type: 'openai', has_api_key: true, model_ids: [], legacy: false, managed: false, probeable: true },
    { id: 'empty', label: 'Empty', provider: 'deepseek', type: 'openai', has_api_key: false, model_ids: [], legacy: false, managed: false, probeable: true },
  ],
});
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname.replace(/^\/(webui|api)\//, '/');
  const json = (value, status = 200) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
  let raw = ''; for await (const chunk of req) raw += chunk;
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    const current = models.find((m) => m.is_default);
    res.write(`data: ${JSON.stringify({ type: 'snapshot', session_id: session.id, working_dir: '/fixture', project_hash: 'fixture', provider: current?.provider ?? null, model: current?.model ?? null, mode: 'build', messages: [] })}\n\n`);
    res.write('data: {"type":"state","running":false}\n\n');
    return;
  }
  if (path === '/live/provider') {
    const { provider } = JSON.parse(raw); switched.push(provider);
    return json({ ok: true, provider, model: models.find((m) => m.provider === provider)?.model });
  }
  if (path.startsWith('/model-profiles/') && path.endsWith('/default')) {
    const id = decodeURIComponent(path.split('/')[2]);
    models = models.map((m) => ({ ...m, is_default: m.provider === id }));
    return json({ ok: true, config: {} });
  }
  if (path === '/live/message' || path === '/chat') { sent.push(raw); return json({ ok: true }); }
  if (path === '/auth/status') return json({ logged_in: false });
  if (path === '/auth/login/start') { logins++; return json({ error: 'offline' }, 503); }
  if (path.endsWith('/probe')) {
    return json(path.includes('answers')
      ? { probed: true, ok: true, kind: 'reachable', message: 'ok' }
      : { probed: true, ok: false, kind: 'key_rejected', message: 'The key was refused' });
  }
  if (path === '/models') return unreadable ? json([], 500) : json(models);
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/config') return json(config());
  if (path === '/live/mode') return json({ mode: 'build' });
  if (path === '/live/session' || path === '/live/switch_session') return json({ success: true, ok: true, session_id: session.id });
  if (path.includes('/sessions/resolve/')) return json(session);
  if (path === '/projects/fixture/sessions/' + session.id) return json({ ...session, messages: [] });
  if (path === '/sessions' || path === '/projects/fixture/sessions') return json([session]);
  if (['/chat/active', '/skills', '/projects'].includes(path)) return json([]);
  try {
    const file = resolve(dist, path === '/' ? 'index.html' : '.' + path);
    if (!file.split('\\').join('/').startsWith(dist.split('\\').join('/') + '/')) throw new Error('path');
    const bytes = await readFile(file);
    res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream');
    res.end(bytes);
  } catch { res.writeHead(404); res.end(); }
});
await new Promise((done) => server.listen(0, '127.0.0.1', done));
const base = `http://127.0.0.1:${server.address().port}`;
const browser = await e2eLaunch({ executablePath: process.env.MODEL_CARDS_BROWSER, headless: true });
const errors = [];

async function open({ width, height, lang = 'en', theme = 'light' }) {
  const context = await browser.newContext({ viewport: { width, height }, hasTouch: width <= 600, isMobile: width <= 600 });
  await context.addInitScript(([lang, theme]) => { localStorage.setItem('atomcode.lang', lang); localStorage.setItem('atomcode.theme', theme); }, [lang, theme]);
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  page.on('pageerror', (error) => errors.push(error.message));
  await page.goto(`${base}/?sync=1&session=${session.id}`);
  const ui = {
    page, context,
    trigger: page.locator('.unified-model-selector .model-selector-trigger'),
    menu: page.locator('.model-menu'),
    search: page.locator('.model-menu-search input'),
    rows: page.locator('.model-menu [role=option]'),
    lit: page.locator('.model-menu .model-card-row.lit .model-item'),
    box: page.locator('textarea.message-input'),
    async show() {
      if (!await ui.trigger.isVisible()) await ui.box.focus();
      await ui.trigger.click();
      await ui.menu.waitFor();
    },
    async type(text) { await ui.box.fill(text); await ui.box.press('Escape'); await ui.box.press('Enter'); },
    shot: (name) => shots && page.screenshot({ path: resolve(shots, `${name}.png`) }),
  };
  return ui;
}
const fits = async (ui, name) => {
  const box = await ui.menu.boundingBox();
  const view = ui.page.viewportSize();
  assert.ok(box.x >= 0 && box.y >= 0 && box.x + box.width <= view.width && box.y + box.height <= view.height, `${name}: the menu is inside the window ${JSON.stringify(box)}`);
  const list = await ui.page.locator('.model-choice-list').boundingBox();
  assert.ok(list.height >= 90, `${name}: the list keeps room for rows (${list.height})`);
  for (const part of ['.model-menu-search', '.model-effort-stops', '.model-menu-manage']) {
    if (!await ui.page.locator(part).count()) continue;
    const at = await ui.page.locator(part).boundingBox();
    assert.ok(at.y >= box.y && at.y + at.height <= box.y + box.height + 1, `${name}: ${part} is not cut off ${JSON.stringify({ at, box })}`);
  }
};

async function desktop() {
  const ui = await open({ width: 1280, height: 820 });
  const label = ui.page.locator('.unified-model-selector .model-selector-label');
  await ui.page.waitForFunction(() => document.querySelector('.unified-model-selector .model-selector-label')?.textContent === 'glm-5');
  assert.equal(await ui.page.locator('.model-selector-provider').count(), 0, 'a name only one provider has stands alone');
  await ui.show();
  await fits(ui, 'desktop');
  await ui.shot('desktop');
  assert.ok(await ui.search.evaluate((el) => el === document.activeElement), 'typing searches at once');
  assert.deepEqual(await ui.page.locator('.model-menu-account').allTextContents(), ['公司网关', 'DeepSeek'], 'the provider in use leads');
  assert.match(await ui.rows.first().textContent(), /^glm-5Image input · 128K/);
  assert.equal(await ui.rows.first().getAttribute('aria-selected'), 'true');
  assert.match(await ui.rows.nth(2).textContent(), /^日常小模型glm-5-air/, 'a name of its own, over the model it is');

  // Search, arrows, Enter; a model without levels closes the menu.
  await ui.search.fill('glm');
  assert.equal(await ui.rows.count(), 2);
  await ui.search.press('ArrowDown');
  assert.match(await ui.lit.textContent(), /日常小模型/);
  await ui.search.press('ArrowDown');
  assert.match(await ui.lit.textContent(), /日常小模型/, 'the last row is the end');
  await ui.search.press('Enter');
  await ui.menu.waitFor({ state: 'detached' });
  await ui.page.waitForFunction(() => document.querySelector('.unified-model-selector .model-selector-label')?.textContent === '日常小模型');
  assert.deepEqual(switched, ['gw-glm-5-air']);
  assert.ok(await ui.trigger.evaluate((el) => el === document.activeElement), 'focus goes back to the button');

  // Nothing found says so; Esc drops the search, then the menu.
  await ui.show();
  await ui.search.fill('zzz');
  assert.equal(await ui.page.locator('.model-menu-empty').textContent(), 'No matching model');
  await ui.search.press('Enter');
  await ui.search.press('Escape');
  assert.equal(await ui.search.inputValue(), '');
  assert.ok(await ui.rows.count() > 20);
  await ui.search.press('Escape');
  await ui.menu.waitFor({ state: 'detached' });
  assert.equal(switched.length, 1, 'Enter on an empty list picks nothing');

  // A model with levels keeps the menu open on them, its row where it was.
  await ui.show();
  await ui.search.fill('deepseek');
  const before = await ui.rows.allTextContents();
  await ui.rows.filter({ hasText: '1M' }).click();
  await ui.page.locator('.model-effort-panel').waitFor();
  assert.deepEqual(await ui.rows.allTextContents(), before, 'the rows stay put under the pointer');
  assert.equal(await ui.page.getByRole('slider').getAttribute('aria-valuetext'), 'Low');
  await ui.shot('desktop-effort');
  await ui.page.keyboard.press('Escape');
  await ui.page.keyboard.press('Escape');
  await ui.menu.waitFor({ state: 'detached' });

  // Two providers serve this name: the button tells which, the name whole.
  assert.equal(await ui.page.locator('.model-selector-provider').textContent(), 'DeepSeek');
  assert.ok(await label.evaluate((el) => el.scrollWidth <= el.clientWidth), 'the model name is not cut for the provider');
  const chip = await ui.trigger.boundingBox();
  const send = await ui.page.locator('.btn-send').boundingBox();
  assert.ok(send.x - chip.x - chip.width <= 12, 'the button sits beside the send button');
  await ui.shot('desktop-chip');

  // /model: one match switches, several are offered, none is said.
  switched = [];
  await ui.type('/model some-model-7');
  await ui.page.waitForFunction(() => document.querySelector('.unified-model-selector .model-selector-label')?.textContent === 'vendor/some-model-7');
  assert.deepEqual(switched, ['gw-m7']);
  await ui.type('/model glm');
  await ui.menu.waitFor();
  assert.equal(await ui.search.inputValue(), 'glm');
  assert.equal(await ui.rows.count(), 2);
  await ui.page.mouse.click(600, 200);
  await ui.menu.waitFor({ state: 'detached' });
  await ui.type('/model nope');
  await ui.page.getByText('No model is called "nope"').waitFor();
  await ui.type('/model');
  await ui.menu.waitFor();
  assert.equal(await ui.search.inputValue(), '');
  assert.deepEqual(switched, ['gw-m7'], 'opening the menu switches nothing');

  // The composer is rebuilt when a first notice moves it off the landing page;
  // that must not open the menu a second time.
  await ui.search.press('Escape');
  await ui.page.reload();
  await ui.trigger.waitFor();
  await ui.type('/model');
  await ui.menu.waitFor();
  await ui.search.press('Escape');
  await ui.menu.waitFor({ state: 'detached' });
  await ui.type('/model nope');
  await ui.page.getByText('No model is called "nope"').waitFor();
  await ui.page.waitForTimeout(300);
  assert.equal(await ui.menu.count(), 0);

  // The settings are one click away.
  await ui.show();
  await ui.page.locator('.model-menu-manage').click();
  await ui.page.locator('.model-config-modal').waitFor();
  assert.equal(await ui.menu.count(), 0);
  // Green only for an endpoint that answered.
  const light = (name) => ui.page.getByRole('region', { name }).locator('.provider-health');
  assert.equal(await light('Answers').getAttribute('class'), 'provider-health neutral');
  assert.equal(await light('Answers').getAttribute('title'), 'Key saved, not checked yet');
  assert.equal(await light('Empty').getAttribute('class'), 'provider-health');
  for (const name of ['Answers', 'Refuses']) await ui.page.getByRole('region', { name }).getByRole('button', { name: 'Check connectivity' }).click();
  await ui.page.waitForFunction(() => document.querySelectorAll('.provider-health.ready').length === 1);
  assert.equal(await light('Answers').getAttribute('class'), 'provider-health ready');
  await ui.page.waitForFunction(() => [...document.querySelectorAll('.provider-health')].some((el) => el.title === 'The key was refused'));
  assert.equal(await light('Refuses').getAttribute('class'), 'provider-health');
  await ui.context.close();
}

async function small(width, height) {
  models = full().map((m) => ({ ...m, is_default: m.provider === 'deepseek-v4-pro' }));
  const ui = await open({ width, height, lang: 'zh', theme: width === 390 ? 'dark' : 'light' });
  await ui.page.waitForFunction(() => document.querySelector('.unified-model-selector .model-selector-label')?.textContent === 'deepseek-v4-pro');
  await ui.show();
  await fits(ui, `${width}x${height}`);
  if (width <= 600) {
    assert.ok(!await ui.search.evaluate((el) => el === document.activeElement), 'the keyboard is not raised over the list');
    assert.ok((await ui.rows.first().boundingBox()).height >= 44, 'rows are large enough to tap');
  }
  await ui.shot(`${width}x${height}`);
  await ui.context.close();
}

async function unreadableList() {
  unreadable = true;
  const ui = await open({ width: 1280, height: 820 });
  await ui.trigger.waitFor();
  await ui.type('/model glm');
  await ui.page.getByText('Could not load the model list. Retrying').waitFor();
  unreadable = false;
  // It arrives while the menu is open, on the name that was asked for.
  await ui.page.waitForFunction(() => document.querySelectorAll('.model-menu [role=option]').length === 2);
  assert.equal(await ui.search.inputValue(), 'glm');
  await ui.context.close();
}

async function nothingSetUp() {
  models = []; sent = [];
  const ui = await open({ width: 1280, height: 820 });
  await ui.page.waitForFunction(() => document.querySelector('.unified-model-selector .model-selector-label')?.textContent === 'No model');
  await ui.box.fill('hello there');
  await ui.box.press('Enter');
  await ui.menu.waitFor();
  assert.equal(await ui.box.inputValue(), 'hello there', 'the message is not lost');
  assert.deepEqual(sent, []);
  await ui.shot('no-model');
  await ui.page.getByRole('button', { name: 'Sign in', exact: true }).last().click();
  await ui.page.getByText('offline').waitFor();
  assert.equal(logins, 1, 'signing in starts, and its failure is said');
  await ui.show();
  await ui.menu.getByRole('button', { name: 'Add model provider' }).click();
  await ui.page.locator('.model-config-modal form, .model-config-modal .account-form, .model-config-modal input').first().waitFor();
  await ui.shot('no-model-add');
  await ui.page.keyboard.press('Escape');
  // The first model arrives: the button follows, and the message can go.
  models = full();
  await ui.page.waitForFunction(() => document.querySelector('.unified-model-selector .model-selector-label')?.textContent === 'glm-5');
  await ui.context.close();
}

try {
  await desktop();
  await small(390, 844);
  await small(320, 568);
  await small(844, 390);
  models = full();
  await unreadableList();
  await nothingSetUp();
  assert.deepEqual(errors, [], 'no page errors');
  console.log('model menu: ok');
} finally {
  await browser.close();
  server.closeAllConnections();
  server.close();
}
