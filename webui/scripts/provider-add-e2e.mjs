// Adding a provider in three steps: choose it, give its key, tick models. The
// page lists the models by itself, and ends on the provider just added.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { mkdir, readFile } from 'node:fs/promises';
import { extname, resolve } from 'node:path';
import assert from 'node:assert/strict';

const dist = resolve(import.meta.dirname, '../dist');
const shots = process.env.PROVIDER_ADD_SHOTS;
if (shots) await mkdir(shots, { recursive: true });
const preset = (id, display_name, url, more = {}) => ({ id, display_name, type: 'openai', default_base_url: url, requires_api_key: true, discoverable: true, ...more });
const presets = process.env.PROVIDER_ADD_PRESETS ? JSON.parse(await readFile(process.env.PROVIDER_ADD_PRESETS, 'utf8')) : [
  preset('deepseek', 'DeepSeek', 'https://api.deepseek.com/v1'),
  preset('zhipu', 'Zhipu AI', 'https://open.bigmodel.cn/api/paas/v4'),
  preset('zhipu-coding', 'Zhipu AI Coding Plan', 'https://open.bigmodel.cn/api/coding/paas/v4'),
  preset('taotoken', 'TaoToken', 'https://taotoken.net/api/v1', { connections: [
    { type: 'openai', base_urls: ['https://taotoken.net/api/v1'] }, { type: 'anthropic', base_urls: ['https://taotoken.net/api'] }] }),
  preset('by-hand', 'No Listing', 'https://plain.example/v1', { discoverable: false }),
];
const protocols = [
  { id: 'openai-compatible', display_name: 'OpenAI compatible', type: 'openai', requires_api_key: false, discoverable: true },
  { id: 'anthropic-compatible', display_name: 'Anthropic compatible', type: 'anthropic', requires_api_key: false, discoverable: true },
];
const account = (id, label, more = {}) => ({ id, label, provider: id, type: 'openai', base_url: `https://${id}.example/v1`, has_api_key: true, model_ids: [], legacy: false, managed: false, probeable: true, discoverable: true, ...more });
const listing = [
  { id: 'qwen3.5-plus', context_window: 1000000, supports_vision: true },
  { id: 'qwen3.5-flash', context_window: 256000 },
  { id: 'kimi-k2.5', name: 'Kimi K2.5', context_window: 256000, supports_vision: true, reasoning_effort_levels: ['low', 'high'] },
  ...Array.from({ length: 40 }, (_, i) => ({ id: `vendor/some-model-${i}`, context_window: 128000 })),
];
let config, asked, written, probed, answer;
function reset() {
  asked = []; written = []; probed = []; answer = { models: listing };
  config = {
    path: '/fixture/config.toml', provider_presets: presets, provider_protocols: protocols, notifications: { enabled: false },
    reasoning_effort_levels: ['low', 'medium', 'high'],
    provider_accounts: [account('aaa', 'AAA', { model_ids: ['aaa/old'] }), ...Array.from({ length: 6 }, (_, i) => account(`own${i}`, `Own ${i}`)), account('zzz', 'ZZZ')],
    providers: [{ name: 'aaa/old', model: 'old', account: 'aaa', type: 'openai', is_default: true, context_window: 128000, has_api_key: true }],
  };
}
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://fixture').pathname;
  const json = (value, status = 200) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
  let raw = ''; for await (const chunk of req) raw += chunk;
  if (path === '/live') { res.writeHead(200, { 'Content-Type': 'text/event-stream' }); res.write('data: {"type":"state","running":false}\n\n'); return; }
  if (path === '/providers/discover-models') { asked.push(JSON.parse(raw)); return json(answer, answer.error ? 502 : 200); }
  if (path === '/provider-accounts' && req.method === 'POST') {
    const body = JSON.parse(raw); written.push(body);
    const id = body.id ?? body.provider;
    const label = body.display_name ?? presets.find((p) => p.id === body.provider)?.display_name ?? id;
    config.provider_accounts.push(account(id, label, { provider: body.provider, base_url: body.base_url, model_ids: body.models.map((m) => `${id}/${m.model}`) }));
    for (const [i, m] of body.models.entries()) {
      if (body.set_default && i === 0) for (const p of config.providers) p.is_default = false;
      config.providers.push({ name: `${id}/${m.model}`, model: m.model, account: id, type: 'openai', is_default: body.set_default && i === 0, has_api_key: true, context_window: m.context_window });
    }
    return json({ account: id, models: body.models.map((m) => `${id}/${m.model}`), config }, 201);
  }
  if (path.endsWith('/probe')) { probed.push(path); return json({ probed: true, ok: true, kind: 'reachable', message: 'ok' }); }
  if (path === '/config' || path === '/config/reload') return json(config);
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (['/models', '/projects', '/sessions', '/skills', '/chat/active'].includes(path)) return json([]);
  if (path === '/live/mode' || path === '/approval_mode') return json({ ok: true, mode: 'build' });
  try {
    const file = resolve(dist, path === '/' ? 'index.html' : '.' + path);
    if (!file.split('\\').join('/').startsWith(dist.split('\\').join('/') + '/')) throw new Error('path');
    const bytes = await readFile(file);
    res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream');
    res.end(bytes);
  } catch { res.writeHead(404); res.end(); }
});
await new Promise((done) => server.listen(0, '127.0.0.1', done));
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await e2eLaunch({ executablePath: process.env.PROVIDER_BROWSER, headless: true });
const errors = [];
let page;

async function open({ width = 1200, height = 900, lang = 'en', touch = false } = {}) {
  reset();
  await page?.context().close();
  const context = await browser.newContext({ viewport: { width, height }, hasTouch: touch, isMobile: touch });
  await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  page = await context.newPage();
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript((lang) => { localStorage.setItem('atomcode.lang', lang); localStorage.setItem('atomcode.onboarding.done', '1'); }, lang);
  await page.goto(origin);
  if (width < 768) await page.locator('.mobile-menu-btn').click();
  await page.locator('.sidebar-settings-btn:visible, .rail-btn-settings:visible').first().click();
  await page.getByRole('button', { name: lang === 'en' ? 'Models' : '模型', exact: true }).click();
  await page.locator('.model-provider-add').click();
  const form = page.locator('.add-provider-card');
  await form.waitFor();
  return {
    form,
    search: form.getByRole('combobox'),
    vendors: form.getByRole('option'),
    key: form.getByLabel('API Key', { exact: true }),
    address: form.getByRole('textbox', { name: 'Base URL', exact: true }),
    models: form.getByRole('listbox', { name: lang === 'en' ? 'Models' : '模型' }).getByRole('option'),
    add: form.locator('.add-model-actions .btn-primary'),
    blocked: form.locator('.form-blocker'),
  };
}
const paste = async (text) => {
  await page.evaluate((text) => navigator.clipboard.writeText(text), text);
  await page.keyboard.press('ControlOrMeta+V');
};
const shot = async (name) => { if (shots) await page.screenshot({ path: `${shots}/${name}.png` }); };
const settle = (ms = 500) => page.waitForTimeout(ms);
const inView = (locator) => locator.evaluate((element) => {
  const box = element.getBoundingClientRect();
  const over = document.elementFromPoint(box.x + box.width / 2, box.y + Math.min(box.height / 2, 12));
  return box.top >= 0 && box.top < innerHeight && element.contains(over);
});

try {
  // The whole way with the keyboard: a few letters, the key, a model.
  let ui = await open();
  assert.ok(await inView(ui.form), 'the form opens in view, under however many providers');
  assert.ok(await ui.search.evaluate((element) => element === document.activeElement), 'typing searches at once');
  await shot('1-provider');
  await page.keyboard.type('tao');
  assert.deepEqual(await ui.vendors.locator('.search-list-name').allInnerTexts(), ['TaoToken', 'Custom API']);
  await page.keyboard.press('Enter');
  assert.ok(await ui.key.evaluate((element) => element === document.activeElement), 'then the key is asked for');
  assert.equal(await ui.key.getAttribute('placeholder'), 'Paste the API key', 'a required key is not called optional');
  await ui.form.locator('summary').getByText('OpenAI · https://taotoken.net/api/v1').waitFor();
  assert.ok(!await ui.address.isVisible(), 'an address that has an answer is not a question');
  await shot('2-key');
  assert.equal(asked.length, 0, 'nothing is asked before there is a key');
  await paste('tao-key');
  await ui.models.first().waitFor();
  assert.deepEqual(asked.map(({ base_url, api_key, type }) => ({ base_url, api_key, type })), [{ base_url: 'https://taotoken.net/api/v1', api_key: 'tao-key', type: 'openai' }]);
  assert.equal(await ui.models.count(), listing.length);
  assert.equal(await ui.blocked.innerText(), 'Choose at least one model');
  assert.ok(await ui.add.isDisabled());
  await ui.form.getByLabel('Search models').fill('kimi');
  await page.keyboard.press('Enter');
  assert.equal(await ui.models.first().getAttribute('aria-selected'), 'true');
  await ui.form.getByLabel('Search models').press('Escape');
  await ui.models.filter({ hasText: 'qwen3.5-plus' }).click();
  await ui.form.getByText('Make Kimi K2.5 the default model').waitFor();
  await ui.form.getByText('2 selected · adjust settings').waitFor();
  assert.equal(asked.length, 1, 'ticking asks nothing again');
  await shot('3-models');
  assert.ok(await inView(ui.add), 'the last button is within reach of the list');
  await ui.add.click();
  await ui.form.waitFor({ state: 'detached' });
  assert.equal(written.length, 1);
  assert.deepEqual(written[0], {
    provider: 'taotoken', protocol: 'openai', base_url: 'https://taotoken.net/api/v1', api_key: 'tao-key', headers: {}, set_default: false,
    models: [
      { model: 'kimi-k2.5', display_name: 'Kimi K2.5', context_window: 256000, supports_vision: true, reasoning_effort_levels: ['low', 'high'] },
      { model: 'qwen3.5-plus', context_window: 1000000, supports_vision: true },
    ],
  });
  const card = page.getByRole('region', { name: 'TaoToken' });
  await card.getByText('Added', { exact: true }).waitFor();
  await card.getByText('✓ Connected').waitFor();
  assert.ok(await inView(card.locator('.provider-card-head')), 'the new provider is in view');
  assert.ok(await card.evaluate((element) => element === document.activeElement), 'and holds the keyboard');
  assert.deepEqual(probed, ['/provider-accounts/taotoken/probe']);
  await shot('4-added');

  // A key typed by hand goes nowhere until it is whole.
  ui = await open();
  await page.keyboard.type('deepseek');
  await page.keyboard.press('Enter');
  // A paste that brought no text does not make the next letter a whole key.
  await ui.key.evaluate((element) => element.dispatchEvent(new ClipboardEvent('paste', { bubbles: true })));
  await page.keyboard.type('half-a-key', { delay: 20 });
  await settle();
  assert.equal(asked.length, 0, 'a key half typed is not sent');
  await page.keyboard.press('Enter');
  await ui.models.first().waitFor();
  assert.equal(asked.length, 1);
  assert.equal(asked[0].api_key, 'half-a-key');
  // The button asks once, not again behind the click that left the field.
  await ui.key.press('End');
  await page.keyboard.type('-longer');
  await ui.form.getByRole('button', { name: 'Fetch available models' }).click();
  await ui.models.first().waitFor();
  await settle();
  assert.deepEqual(asked.map((body) => body.api_key), ['half-a-key', 'half-a-key-longer']);
  // Another vendor gets neither the key nor the ticks.
  await ui.models.first().click();
  await ui.form.getByRole('button', { name: 'Change' }).click();
  await ui.search.fill('智谱');
  assert.deepEqual(await ui.vendors.locator('.search-list-name').allInnerTexts(), [...presets.filter((p) => p.id.startsWith('zhipu')).map((p) => p.display_name), 'Custom API'], 'a vendor answers to its Chinese name');
  await ui.search.press('ArrowDown');
  await ui.search.press('Enter');
  await ui.form.getByText('Zhipu AI Coding Plan').waitFor();
  assert.equal(await ui.key.inputValue(), '');
  assert.equal(await ui.blocked.innerText(), 'Enter the API key');
  assert.equal(await ui.form.getByText('selected · adjust').count(), 0);
  await settle();
  assert.equal(asked.length, 2, 'no key, no question');
  // Looking and coming back keeps what was typed.
  await ui.key.fill('zhipu-key');
  await ui.form.getByRole('button', { name: 'Change' }).click();
  await ui.vendors.filter({ hasText: 'Zhipu AI Coding Plan' }).click();
  assert.equal(await ui.key.inputValue(), 'zhipu-key');

  // A refused key says so, and leaves two ways on.
  ui = await open();
  answer = { error: 'HTTP 401: check the API key' };
  await ui.vendors.filter({ hasText: 'TaoToken' }).click();
  await paste('wrong');
  await ui.form.getByRole('alert').getByText('HTTP 401').waitFor();
  answer = { models: listing };
  await ui.key.fill('');
  await ui.key.focus();
  await paste('right');
  await ui.models.first().waitFor();
  assert.equal(await ui.form.getByRole('alert').count(), 0);
  // Another protocol is another listing, without asking for the key again.
  await ui.form.locator('summary').first().click();
  await ui.form.locator('.custom-select-trigger').first().click();
  await ui.form.locator('.custom-select-option').getByText('Anthropic', { exact: true }).click();
  await ui.models.first().waitFor();
  assert.deepEqual([asked.at(-1).type, asked.at(-1).base_url, asked.at(-1).api_key], ['anthropic', 'https://taotoken.net/api', 'right']);
  await ui.form.getByRole('button', { name: 'Enter a model ID by hand' }).click();
  await page.keyboard.type('my-own-model');
  await ui.form.getByText('Make my-own-model the default model').click();
  await ui.add.click();
  await ui.form.waitFor({ state: 'detached' });
  assert.deepEqual(written[0].models, [{ model: 'my-own-model' }]);
  assert.equal(written[0].set_default, true);
  assert.equal(written[0].protocol, 'anthropic');

  // An address of one's own: no id to think up.
  ui = await open();
  await page.keyboard.type('nobody has this name');
  assert.deepEqual(await ui.vendors.locator('.search-list-name').allInnerTexts(), ['Custom API']);
  await page.keyboard.press('Enter');
  assert.ok(await ui.address.evaluate((element) => element === document.activeElement), 'the address comes first');
  assert.equal(await ui.blocked.innerText(), 'Enter a valid base URL (http or https)', 'not an id nobody asked for');
  await page.keyboard.type('https://api.own0.com/v1', { delay: 5 });
  await settle();
  assert.equal(asked.length, 0, 'an address half typed is not called');
  await ui.form.locator('summary').getByText('ID own0-2').waitFor();
  await page.keyboard.press('Tab');
  await settle();
  assert.equal(asked.length, 0, 'an address alone is not called either');
  await paste('own-key');
  await ui.models.first().waitFor();
  await ui.models.first().click();
  await shot('5-custom');
  await ui.add.click();
  await ui.form.waitFor({ state: 'detached' });
  assert.deepEqual([written[0].id, written[0].provider, written[0].base_url, written[0].api_key], ['own0-2', 'openai-compatible', 'https://api.own0.com/v1', 'own-key']);

  // Nothing to list: the row to type into is there already.
  if (presets.some((p) => p.id === 'by-hand')) {
    ui = await open();
    await ui.vendors.filter({ hasText: 'No Listing' }).click();
    await paste('plain-key');
    await ui.form.getByRole('textbox', { name: 'Model ID', exact: true }).fill('only-model');
    await settle();
    assert.equal(asked.length, 0);
    await ui.add.click();
    await ui.form.waitFor({ state: 'detached' });
    assert.deepEqual(written[0].models, [{ model: 'only-model' }]);
  }

  // Searching is not an edit; a key is.
  ui = await open();
  await page.keyboard.type('tao');
  await page.locator('.model-config-modal > .modal-header .modal-close').click();
  await ui.form.waitFor({ state: 'detached' });
  ui = await open();
  await page.keyboard.type('tao');
  await page.keyboard.press('Enter');
  await paste('kept');
  await page.locator('.model-config-modal > .modal-header .modal-close').click();
  await page.locator('.modal-card-sm').waitFor();
  assert.ok(await ui.form.isVisible(), 'closing over a key asks first');

  // More models under a provider that has a key: the list is there at once.
  ui = await open();
  await ui.form.getByRole('button', { name: 'Cancel' }).click();
  answer = { models: [{ id: 'old' }, { id: 'new', context_window: 64000 }] };
  const saved = page.getByRole('region', { name: 'AAA' });
  await saved.getByRole('button', { name: 'Add models' }).click();
  await saved.getByRole('option', { name: /^old/ }).waitFor();
  assert.ok(await saved.getByRole('option', { name: /^old/ }).isDisabled(), 'one already there is not offered twice');
  assert.deepEqual(asked.map(({ provider_name, api_key }) => ({ provider_name, api_key })), [{ provider_name: 'aaa', api_key: undefined }]);
  await saved.getByRole('option', { name: /^new/ }).click();
  assert.ok(await saved.locator('.inline-editor .btn-primary').isEnabled());

  // A phone.
  for (const [width, height] of [[390, 844], [320, 568]]) {
    ui = await open({ width, height, lang: 'zh', touch: true });
    assert.ok(!await ui.search.evaluate((element) => element === document.activeElement), 'no keyboard over the list');
    await shot(`phone-${width}-1`);
    await ui.search.fill('tao');
    await ui.vendors.first().tap();
    await ui.key.focus();
    await paste('tao-key');
    await ui.models.first().waitFor();
    await ui.models.first().tap();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'no sideways scrolling');
    await ui.add.scrollIntoViewIfNeeded();
    await shot(`phone-${width}-2`);
    await ui.add.tap();
    await ui.form.waitFor({ state: 'detached' });
    assert.ok(await inView(page.getByRole('region', { name: 'TaoToken' }).locator('.provider-card-head')));
  }
  assert.deepEqual(errors, []);
  console.log('PASS: provider search, key, models listed by themselves, ticks, custom address, listing failures, more models, phones');
} catch (error) {
  await page.screenshot({ path: `${shots ?? '/tmp'}/provider-add-failure.png` });
  console.error((await page.locator('.model-config-modal').innerText().catch(() => '')).slice(-2500));
  console.error(JSON.stringify({ asked, written, errors }).slice(0, 1500));
  throw error;
} finally {
  await browser.close();
  server.closeAllConnections();
  await new Promise((done) => server.close(done));
}
