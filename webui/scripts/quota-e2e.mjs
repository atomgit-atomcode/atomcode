// Exercise the real sidebar with a synthetic account, without a running daemon.
import { createServer } from 'vite';
import { e2eLaunch } from './e2e-launch.mjs';
import assert from 'node:assert/strict';

const fixture = `
import { h, render } from 'preact';
import { Sidebar } from '/src/components/Sidebar.tsx';
import { SettingsProvider } from '/src/settings.tsx';
import '/src/styles/theme.css';
import '/src/styles/app.css';
import '/src/index.css';
window.show = (collapsed = false) => render(h(SettingsProvider, null, h(Sidebar, {
  open: true, collapsed, activeSessionId: null, onOpenRemote() { window.remoteOpened = true; }, onNew() {},
  onOpenSourceControl() { window.gitOpens = (window.gitOpens || 0) + 1; },
  onOpenPackages() { window.packageOpens = (window.packageOpens || 0) + 1; },
  onOpenCwd() {}, onSelect() {}, onOpenSettings() {}, onToggleCollapse() { window.show(!collapsed); },
})), document.getElementById('root'));
window.show();
`;
const server = await createServer({ server: { host: '127.0.0.1', port: 0 }, plugins: [{
  name: 'quota-fixture',
  resolveId(id) { if (id === '/__quota.js') return '\0quota.js'; },
  load(id) { if (id === '\0quota.js') return fixture; },
}] });
await server.listen();
const browser = await e2eLaunch({ headless: true, executablePath: process.env.QUOTA_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' });
try {
  for (const width of [1100, 390]) {
    const mobile = width === 390;
    const page = await browser.newPage({ viewport: { width, height: 760 }, hasTouch: mobile });
    page.setDefaultTimeout(5000);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.addInitScript(mobile => {
      localStorage.setItem('atomcode.lang', mobile ? 'en' : 'zh');
      localStorage.setItem('atomcode.theme', mobile ? 'dark' : 'light');
    }, mobile);
    const base = server.resolvedUrls.local[0];
    await page.route(url => ['/__quota', '/webui/__quota'].includes(url.pathname), r => r.fulfill({ contentType: 'text/html', body:
      '<!doctype html><meta name="viewport" content="width=device-width"><div id="root" style="display:flex;height:100vh"></div><script type="module" src="/__quota.js"></script>' }));
    for (const path of ['projects', 'sessions', 'skills']) {
      await page.route(url => url.pathname === '/' + path || url.pathname === '/api/' + path, r => r.fulfill({ json: [] }));
    }
    let loggedIn = true, reads = 0;
    let username = 'TheoCui-with-a-very-long-account-name';
    await page.route('**/auth/status', r => r.fulfill({ json: {
      logged_in: loggedIn, user: { username },
    } }));
    const quota = n => ({ window_hours: 5, remaining_percent: n, next_reset_display: '14:30' });
    let data = { available: true, plan: { name: 'Pro' }, windows: [quota(66)] };
    await page.route('**/codingplan/usage/summary', r => {
      reads++;
      return r.fulfill(reads > 1 && data ? { json: data } : { status: 503 });
    });
    await page.goto(base + '__quota', {timeout: 30000});
    const ring = page.locator('.quota-ring');
    const panel = page.locator('.quota-panel');
    const refresh = () => panel.locator('button').click();
    await ring.waitFor();
    assert.match(await ring.getAttribute('aria-label'), /额度暂时不可用|Usage unavailable/);
    await ring.click();
    await refresh();
    await page.locator('.quota-ring[aria-label*="66%"]').waitFor();
    await page.keyboard.press('Escape');
    await panel.waitFor({ state: 'detached' });
    const git = page.getByRole('button', { name: mobile ? 'Source control' : '源代码管理', exact: true });
    const runtimes = page.getByRole('button', { name: mobile ? 'Runtime environments' : '运行环境', exact: true });
    assert.equal(await runtimes.count(), 0);
    assert(await git.evaluate(el => !!el.closest('.session-group-header')));
    await git.click();
    assert.equal(await page.evaluate(() => window.gitOpens), 1);
    const account = page.locator('.sidebar-account');
    await account.click();
    await page.locator('.settings-plan').getByText('Pro').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('.settings-menu').waitFor({ state: 'detached' });
    await account.press('Enter');
    await page.locator('.settings-menu').getByText(mobile ? 'Remote access' : '远程访问').click();
    await page.locator('.settings-menu').waitFor({ state: 'detached' });
    assert.equal(await page.evaluate(() => window.remoteOpened), true);
    await account.click();
    await runtimes.click();
    await page.locator('.settings-menu').waitFor({ state: 'detached' });
    assert.equal(await page.evaluate(() => window.packageOpens), 1);
    if (!mobile) {
      await ring.hover();
      assert.match(await page.locator('.quota-hint').innerText(), /5 小时限额 · 剩余 66%/);
      await page.locator('.session-list').evaluate(el => el.style.width = '180px');
      assert(await page.locator('.sidebar-bottom').evaluate(el => el.scrollWidth <= el.clientWidth));
      const header = page.locator('.session-group-header');
      assert(await header.evaluate(el => el.scrollWidth <= el.clientWidth));
      await header.getByRole('button', { name: '分组方式' }).click();
      assert(await page.locator('.group-by-menu').evaluate(el => el.getBoundingClientRect().left >= 0));
      await page.getByRole('menuitemradio', { name: '单列表' }).click();
      await git.click();
      assert.equal(await page.evaluate(() => window.gitOpens), 2);
      await ring.click();
    } else await ring.tap();
    await panel.waitFor();
    assert.match(await panel.innerText(), /14:30/);
    assert(await panel.evaluate(el => el.getBoundingClientRect().right <= innerWidth));
    if (mobile) assert((await panel.boundingBox()).x + (await panel.boundingBox()).width <= 300);
    for (const [n, severity] of [[20, 1], [5, 2], [0, 3]]) {
      data = { available: true, windows: [{ ...quota(90), window_hours: 168 }, quota(n)] };
      await refresh();
      await page.locator('.quota-ring[data-level="' + severity + '"]').waitFor();
      assert.equal(await panel.locator('.quota-window').count(), 2);
    }
    data = null;
    await refresh();
    await panel.locator('.quota-window').first().waitFor({ state: 'detached' });
    assert.doesNotMatch(await panel.innerText(), /%/);
    data = { available: true, windows: [], primary_window: quota(45) };
    await refresh();
    await panel.getByText(/45%/).waitFor();
    await page.keyboard.press('Escape');
    await panel.waitFor({ state: 'detached' });
    if (!mobile) {
      await page.locator('.sidebar-collapse-btn').click();
      assert.equal(await runtimes.count(), 0);
      await git.click();
      assert.equal(await page.evaluate(() => window.gitOpens), 3);
      await page.locator('.sidebar-rail-bottom .quota-ring').click();
      await panel.waitFor();
      await page.mouse.click(500, 200);
      await panel.waitFor({ state: 'detached' });
    }
    const trigger = page.locator('.sidebar-settings-btn, .rail-btn-settings');
    await trigger.click();
    await runtimes.click();
    assert.equal(await page.evaluate(() => window.packageOpens), 2);
    await trigger.click();
    await page.locator('.settings-menu').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('.settings-menu').waitFor({ state: 'detached' });
    // Keep one old-account response in flight across the auth change.
    await ring.click();
    let release;
    const held = new Promise(resolve => { release = resolve; });
    await page.route('**/codingplan/usage/summary', async route => {
      await held;
      await route.fulfill({ json: { available: true, windows: [quota(99)] } });
    }, { times: 1 });
    const pending = page.waitForRequest('**/codingplan/usage/summary');
    await refresh();
    await pending;
    username = 'second-account';
    data = { available: true, windows: [quota(35)] };
    const checkAuth = () => page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await checkAuth();
    await page.locator('.quota-ring[aria-label*="35%"]').waitFor();
    release();
    await panel.waitFor({ state: 'detached' });
    await ring.click();
    assert.match(await panel.innerText(), /35%/);
    loggedIn = false;
    await checkAuth();
    await ring.waitFor({ state: 'detached' });
    await panel.waitFor({ state: 'detached' });
    const before = reads;
    await page.reload();
    await page.locator('.sidebar-account-btn').waitFor();
    assert.equal(await ring.count(), 0);
    assert.equal(reads, before);
    await trigger.click();
    await runtimes.click();
    assert.equal(await page.evaluate(() => window.packageOpens), 1);
    // First relay read fails, the next succeeds without a minute's polling delay.
    loggedIn = true;
    reads = 0;
    await page.goto(base + 'webui/__quota#relay=' + 'a'.repeat(32) + '&token=' + 'b'.repeat(32));
    await page.locator('.quota-ring[aria-label*="35%"]').waitFor();
    assert.equal(reads, 2);
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log('Quota sidebar checks passed');
} finally {
  await browser.close();
  await server.close();
}
