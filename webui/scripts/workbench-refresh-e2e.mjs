// Isolated browser regression: no daemon, filesystem writes or model calls.
import { createServer } from 'vite';
import { e2eLaunch } from './e2e-launch.mjs';
import assert from 'node:assert/strict';
import { resolve } from 'node:path';
const fixture = `
import { h, render } from 'preact';
import { Workbench } from '/src/components/Workbench.tsx';
import { SettingsProvider } from '/src/settings.tsx';
import '/src/styles/theme.css'; import '/src/styles/app.css';
localStorage.setItem('atomcode.lang', 'en');
sessionStorage.setItem('workbench:refresh-test', JSON.stringify({files:[],terminals:[],tab:'files'}));
render(h(SettingsProvider, null, h(Workbench, {session:'refresh-test',cwd:'/project',onClose:()=>{}})), document.getElementById('root'));
`;
const server = await createServer({ root: resolve(import.meta.dirname, '..'), server: { host: '127.0.0.1', port: 0 }, plugins: [{
  name: 'workbench-refresh-fixture',
  configureServer(server) { server.middlewares.use((req, res, next) => {
    if (!['/__refresh_fixture', '/webui/__refresh_fixture'].includes(req.url)) return next();
    res.setHeader('Content-Type', 'text/html');
    res.end('<!doctype html><html><head><meta name="viewport" content="width=device-width, initial-scale=1"></head><body><div id="root"></div><script type="module" src="/__refresh_fixture.js"></script></body></html>');
  }); },
  resolveId(id) { if (id === '/__refresh_fixture.js') return '\0refresh-fixture.js'; },
  load(id) { if (id === '\0refresh-fixture.js') return fixture; },
}] });
await server.listen();
let browser;
try {
  browser = await e2eLaunch({ executablePath: process.env.WORKBENCH_BROWSER || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await browser.newPage({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  let hold = false, failFiles = false, pending = [], previewReads = 0;
  const rows = [{ name: 'folder', directory: true }, ...Array.from({ length: 40 }, (_, i) => ({ name: `file-${i}.txt`, directory: false }))];
  await page.route('**/workbench/files?*', async route => {
    if (hold) await new Promise(resolve => pending.push(resolve));
    if (failFiles) return route.fulfill({ status: 503, json: { error: 'directory temporarily unavailable' } });
    const path = new URL(route.request().url()).searchParams.get('path');
    await route.fulfill({ json: path ? [{ name: 'child.txt', directory: false }] : rows });
  });
  await page.route('**/workbench/preview?*', route => {
    previewReads++;
    return route.fulfill({ contentType: 'text/plain', body: Array.from({ length: 100 }, (_, i) => `Line ${i}`).join('\n') });
  });
  await page.clock.install();
  await page.goto(server.resolvedUrls.local[0] + '__refresh_fixture');
  const tree = page.locator('.workbench-tree');
  await tree.getByRole('button', { name: 'file-0.txt', exact: false }).waitFor();
  await tree.evaluate(el => {
    el.scrollTop = 120;
    window.originalRow = el.querySelector('button');
    window.originalScroll = el.scrollTop;
  });
  assert.ok(await page.evaluate(() => window.originalScroll > 0), 'fixture must have a scrolled directory');
  for (const trigger of ['focus', 'timer']) {
    hold = true;
    const request = page.waitForRequest(r => r.url().includes('/workbench/files?'));
    if (trigger === 'focus') await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    else await page.clock.fastForward(10000);
    await request;
    await page.waitForTimeout(80);
    assert.equal(await tree.getByText('Loading directory…').count(), 0);
    assert.equal(await tree.getByRole('button').count(), rows.length);
    assert.ok(await tree.evaluate(el => el.querySelector('button') === window.originalRow && el.scrollTop === window.originalScroll));
    const response = page.waitForResponse(r => r.url().includes('/workbench/files?'));
    hold = false; pending.splice(0).forEach(resolve => resolve());
    await response;
    await page.waitForTimeout(80);
  }
  // An open file covers the list, which keeps its rows and place behind it.
  const viewTab = page.getByRole('button', { name: 'Files', exact: true });
  await tree.getByRole('button', { name: 'file-9.txt', exact: false }).click();
  await page.locator('.workbench-preview pre').filter({ hasText: 'Line 99' }).waitFor();
  await page.evaluate(() => {
    window.originalPreview = document.querySelector('.workbench-preview');
    window.originalPreview.scrollTop = 80;
  });
  const refreshed = page.waitForResponse(r => r.url().includes('/workbench/files?'));
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await refreshed;
  await page.waitForTimeout(80);
  assert.ok(await page.evaluate(() => document.querySelector('.workbench-preview') === window.originalPreview && window.originalPreview.scrollTop === 80));
  assert.equal(previewReads, 1, 'directory refresh must not reload the file preview');
  await viewTab.click();
  assert.ok(await tree.evaluate(el => el.querySelector('button') === window.originalRow));
  rows.push({ name: 'added.txt', directory: false });
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await tree.getByRole('button', { name: 'added.txt', exact: false }).waitFor();
  failFiles = true;
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.getByRole('alert').filter({ hasText: 'directory temporarily unavailable' }).waitFor();
  assert.equal(await tree.locator(':scope > button').count(), rows.length, 'background failure keeps the cached directory');
  failFiles = false;
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.waitForFunction(() => !document.querySelector('.workbench-error'));
  // A folder opens in place, below its own row.
  hold = true;
  await tree.getByRole('button', { name: 'folder', exact: false }).click();
  await tree.getByText('Loading directory…').waitFor();
  assert.equal(await tree.getByRole('button').count(), rows.length, 'the other rows stay while a folder loads');
  hold = false; pending.splice(0).forEach(resolve => resolve());
  await tree.getByRole('button', { name: 'child.txt', exact: false }).waitFor();
  assert.equal(await tree.locator('button').nth(1).textContent(), 'child.txt');
  assert.equal(await tree.getByRole('button', { name: 'folder' }).getAttribute('aria-expanded'), 'true');
  // Closing it hides its rows; reopening shows the known ones while they refresh.
  await tree.getByRole('button', { name: 'folder' }).click();
  assert.equal(await tree.getByRole('button', { name: 'child.txt' }).count(), 0);
  await tree.getByRole('button', { name: 'added.txt', exact: false }).waitFor();
  hold = true;
  const slowRequest = page.waitForRequest(r => new URL(r.url()).pathname === '/workbench/files' && new URL(r.url()).searchParams.get('path') === 'folder');
  await tree.getByRole('button', { name: 'folder', exact: false }).click();
  await slowRequest;
  await tree.getByRole('button', { name: 'child.txt' }).waitFor();
  hold = false;
  await tree.getByRole('button', { name: 'folder' }).click();
  await tree.getByRole('button', { name: 'added.txt', exact: false }).waitFor();
  pending.splice(0).forEach(resolve => resolve());
  await page.waitForTimeout(80);
  assert.equal(await tree.getByRole('button', { name: 'child.txt', exact: false }).count(), 0);
  // Searching covers the tree; a folder found there is opened in it.
  const searches = [];
  let answer = () => ({ json: { path: '/project', more: true, matches: [{ path: 'folder/deep/child.txt', is_dir: false }, { path: 'folder/child/', is_dir: true }] } });
  await page.route('**/fs/search?*', route => { searches.push(new URL(route.request().url()).search); return route.fulfill(answer()); });
  const search = page.getByLabel('Search files by name'), results = page.locator('.workbench-results');
  const type = async text => { await search.fill(text); await page.clock.runFor(200); };
  await type('child');
  await results.getByRole('button').first().waitFor();
  assert.equal(await tree.isVisible(), false);
  assert.match(await results.getByRole('button').first().textContent(), /^child\.txt/);
  assert.deepEqual(searches, ['?path=%2Fproject&q=child&names=true']);
  await results.getByText('Showing the first 2.').waitFor();
  await results.getByRole('button', { name: /^child(?!\.)/ }).click();
  assert.equal(await search.inputValue(), '');
  assert.equal(await tree.locator('[aria-expanded=true]').count(), 1);
  answer = () => ({ json: { path: '/project', matches: [] } });
  await type('nothing');
  await results.getByText(/No matching files/).waitFor();
  answer = () => ({ status: 500, json: { error: 'index unavailable' } });
  await type('broken');
  await results.getByRole('alert').filter({ hasText: 'index unavailable' }).waitFor();
  answer = () => ({ json: { path: '/project', matches: [{ path: 'folder/child.txt', is_dir: false }] } });
  await type('child');
  await results.getByRole('button').first().waitFor();
  await page.waitForFunction(() => document.querySelector('.workbench-results')?.getAttribute('aria-busy') === 'false');
  await search.press('Enter');
  await page.locator('.workbench-preview pre').filter({ hasText: 'Line 99' }).waitFor();
  assert.equal(await results.isVisible(), false);
  await viewTab.click();
  assert.equal(await results.isVisible(), true, 'the results are still there after looking at a file');
  await search.press('Escape');
  assert.equal(await tree.isVisible(), true);
  let gitState = 'absent';
  await page.route('**/workbench/git?*', route => gitState === 'absent'
    ? route.fulfill({ status: 400, json: { error: 'This workspace is not a Git repository', code: 'workspace_not_git_repository' } })
    : gitState === 'failure'
      ? route.fulfill({ status: 400, json: { error: 'Git permission denied' } })
      : route.fulfill({ json: [] }));
  await page.getByRole('button', { name: 'Git', exact: true }).click();
  await page.getByText('This directory is not a Git repository. No version changes to show.', { exact: true }).waitFor();
  assert.equal(await page.locator('.workbench-error').count(), 0);
  gitState = 'clean';
  await page.getByTitle('Refresh files', { exact: true }).click();
  await page.getByText('No changed files', { exact: true }).waitFor();
  gitState = 'failure';
  await page.getByTitle('Refresh files', { exact: true }).click();
  await page.getByRole('alert').filter({ hasText: 'Git permission denied' }).waitFor();
  // A background relay miss must not replace the cached rows or show a raw alert.
  const remote = await browser.newPage();
  remote.setDefaultTimeout(5000);
  let attempts = 0;
  let offline = false;
  await remote.route('**/api/workbench/files?*', route => {
    attempts++;
    return offline || attempts === 1
      ? route.fulfill({ status: 503, json: { error: { code: 'daemon_offline' } } })
      : route.fulfill({ json: rows });
  });
  await remote.goto(server.resolvedUrls.local[0] + 'webui/__refresh_fixture#relay=' + 'a'.repeat(32) + '&token=' + 'b'.repeat(32));
  const remoteTree = remote.locator('.workbench-tree');
  await remoteTree.getByText('added.txt', { exact: false }).waitFor();
  assert.equal(attempts, 2);
  offline = true;
  await remote.evaluate(() => window.dispatchEvent(new Event('focus')));
  await remoteTree.getByText(/Showing the last directory listing/).waitFor();
  assert.equal(await remote.locator('.workbench-error').count(), 0);
  assert.equal(await remoteTree.locator(':scope > button').count(), rows.length);
  offline = false;
  await remoteTree.getByText('Retry').click();
  await remoteTree.getByRole('status').waitFor({ state: 'detached' });
  await remote.close();
  assert.deepEqual(errors, []);
  console.log('Mobile focus/timer refresh preserves rows, scroll and preview; new files, refresh failures and stale navigation responses behave correctly');
} finally { await browser?.close(); await server.close(); }
