// Run with node scripts/plugin-actions-e2e.mjs. No real install or grant is made.
import assert from 'node:assert/strict';
import { createServer } from 'vite';
import { e2eLaunch } from './e2e-launch.mjs';

const server = await createServer({
  plugins: [{
    name: 'plugin-test-renderer',
    resolveId(id) { if (id === '/renderer.js') return id; },
    load(id) { if (id === '/renderer.js') return "export { h, render } from 'preact'"; },
  }],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
let browser;
try {
  await server.listen();
  browser = await e2eLaunch({ executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const origin = server.resolvedUrls.local[0];
  const rows = ['dsh-pet', 'dsh-workflow-plugin'].map((name, index) => ({
    name, installed_digest: index ? 'workflow-digest' : 'digest', trusted: index === 0, trusted_digest: index === 0 ? 'digest' : null,
    model_allowed: false, runtime: index ? [] : ['dsh-pet: pending (llm)'],
  }));
  const changes = [];
  const grantGate = Promise.withResolvers();
  const installGate = Promise.withResolvers();
  const waitForChange = operation => page.waitForRequest(request =>
    request.url().endsWith('/plugins/dsh') && request.method() === 'POST' &&
    request.postDataJSON().operation === operation);
  await page.route('**/plugins/dsh', async route => {
    if (route.request().method() === 'GET') return route.fulfill({ json: rows });
    const change = route.request().postDataJSON();
    changes.push(change.operation);
    if (change.operation === 'install') await installGate.promise;
    if (change.operation === 'allow-model') {
      await grantGate.promise;
      return route.fulfill({ status: 400, json: { error: 'test failure' } });
    }
    if (change.operation === 'trust') {
      assert.equal(change.digest, 'workflow-digest');
      rows[1].trusted = true;
    }
    await route.fulfill({ status: 204 });
  });
  const base = 'https://example.test/raw';
  let saved;
  await page.route('**/packages/market/config', route => {
    saved = route.request().postDataJSON().base;
    return route.fulfill({ json: { success: true } });
  });
  await page.route('**/packages/market*', route => route.fulfill({ json: saved
    ? { success: true, base: saved, helpers: [{ name: 'test-provider' }] }
    : { success: false, error: 'Git', default_base: base } }));
  await page.route('**/test-page', route => route.fulfill({ contentType: 'text/html', body: '<div id="app"></div>' }));
  await page.goto(origin + 'test-page');
  await page.evaluate(async () => {
    localStorage.setItem('atomcode.lang', 'en');
    const { h, render } = await import('/renderer.js');
    const { SettingsProvider } = await import('/src/settings.tsx');
    const { DshPluginsDialog } = await import('/src/components/SettingsDialogs.tsx');
    const { PackageMarket } = await import('/src/components/PackageMarket.tsx');
    const market = () => render(h(SettingsProvider, {}, h(PackageMarket, {
      installed: [], onChanged() {}, onProviders(values) { document.title = values[0]?.name ?? ''; },
    })), document.querySelector('#app'));
    render(h(SettingsProvider, {}, h(DshPluginsDialog, { onClose: market })), document.querySelector('#app'));
  });
  const button = name => page.getByRole('button', { name, exact: true });
  const grant = button('Allow model access');
  const trust = button('Trust this version');
  const grantStarted = waitForChange('allow-model');
  await grant.click();
  assert.equal((await grantStarted).postDataJSON().digest, 'digest');
  await page.getByText('Processing…').waitFor();
  assert.ok(await grant.isDisabled());
  assert.ok(await trust.isEnabled());
  await trust.click();
  await page.getByText('Queued…').waitFor();
  assert.deepEqual(changes, ['allow-model']);
  grantGate.resolve();
  await trust.waitFor({ state: 'hidden' });
  assert.deepEqual(changes, ['allow-model', 'trust']);
  await page.getByRole('alert').waitFor();
  await page.getByLabel('npm package or pinned Git URL').fill('other@1');
  const installStarted = waitForChange('install');
  await button('Install').click();
  await installStarted;
  await button('Installing…').waitFor();
  assert.ok(await grant.isEnabled());
  installGate.resolve();
  await button('Install').waitFor();
  await page.locator('.modal-close').click();
  await button('Restore default source').click();
  await page.waitForFunction(() => document.title === 'test-provider');
  assert.equal(saved, base);
  assert.deepEqual(errors, []);
  console.log('Plugin actions and market reset passed');
} finally {
  await browser?.close();
  await server.close();
}
