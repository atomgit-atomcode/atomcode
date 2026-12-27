// The working directory and source control dialogs, and what a refusal without
// a message reads like. Real page, synthetic daemon; no repository is touched.
import assert from 'node:assert/strict';
import { e2eLaunch } from './e2e-launch.mjs';
import { startFixture } from './visual-fixture.mjs';

const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER, headless: true });
const fixture = await startFixture({});
try {
  const page = await browser.newPage({ viewport: { width: 1100, height: 760 } });
  page.setDefaultTimeout(8000);
  const errors = []; page.on('pageerror', e => errors.push(e.message));
  await page.addInitScript(() => { localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
  const posts = []; let refuse = false, move = { success: false, message: 'Held by the test', current_dir: '/work/shop-web' };
  const change = (path, status, flags) => ({ path, status, staged: false, unstaged: false, untracked: false, conflicted: false, ...flags });
  const target = { session_id: 's1', expected_root: '/work/shop-web' };
  const git = { repo: true, working_dir: '/work/shop-web', root: '/work/shop-web', branch: 'main', upstream: '', ahead: 0, behind: 0, has_commits: true, remotes: [],
    changes: [change('a.ts', ' M', { unstaged: true }), change('b.ts', '??', { unstaged: true, untracked: true })] };
  await page.route('**/fs/list*', route => {
    const path = new URL(route.request().url()).searchParams.get('path');
    return path === '/gone' ? route.fulfill({ status: 404, body: '' }) : route.fulfill({ json: { path, parent: '/', dirs: ['src'], files: [], os: 'linux' } });
  });
  await page.route('**/cd', route => { posts.push(['cd', route.request().postDataJSON().path]); return route.fulfill({ json: move }); });
  await page.route('**/git/**', route => {
    const name = new URL(route.request().url()).pathname;
    if (name === '/git/status') {
      assert.equal(new URL(route.request().url()).searchParams.get('session_id'), 's1');
      return route.fulfill({ json: git });
    }
    if (name === '/git/credentials') return route.fulfill({ status: 502, contentType: 'text/html', body: '<html>proxy</html>' });
    posts.push([name, route.request().postDataJSON()]);
    if (route.request().postDataJSON().expected_root !== git.root) {
      return route.fulfill({ status: 409, json: { code: 'git_target_changed', error: 'wrong target' } });
    }
    if (name === '/git/stage') git.changes = git.changes.map(c => ({ ...c, staged: true, unstaged: false }));
    if (refuse) return route.fulfill({ status: 409, json: { error: 'hook said no' } });
    if (name === '/git/commit') git.changes = [];
    return route.fulfill({ json: { output: '' } });
  });
  await page.goto(`${fixture.url}/?sync=1&session=s1`);
  await page.locator('.message-input').waitFor();

  await page.getByRole('button', { name: 'Add workspace', exact: true }).click();
  const cwd = page.locator('.cwd-picker');
  const path = cwd.getByRole('textbox', { name: 'Path' });
  await cwd.locator('.dir-item').first().waitFor();
  assert.equal(await cwd.locator('.btn-primary').count(), 1, 'one main action');
  // A path typed but not gone to is the one that is switched to.
  await path.fill('/work/gateway');
  await cwd.getByRole('button', { name: 'Open this directory' }).click();
  await cwd.getByRole('alert').filter({ hasText: 'Held by the test' }).waitFor();
  assert.deepEqual(posts.pop(), ['cd', '/work/gateway']);
  // Going into a folder afterwards replaces it.
  await cwd.locator('.dir-item').first().click();
  assert.match(await path.inputValue(), /\/src$/);
  // A refusal with no message says what it means, without the address.
  await path.fill('/gone'); await path.press('Enter');
  const refusal = cwd.locator('.dir-browser .error');
  await refusal.waitFor();
  assert.match(await refusal.innerText(), /^Not found on the server\..*\(HTTP 404\)$/);
  await cwd.getByRole('button', { name: 'New folder' }).click();
  assert.equal(await cwd.getByRole('textbox', { name: 'Folder name' }).evaluate(el => el === document.activeElement), true);
  await cwd.getByRole('button', { name: 'Cancel' }).click();

  await page.getByRole('button', { name: 'Source control' }).first().click();
  const scm = page.getByRole('dialog', { name: 'Source control' });
  await scm.getByText('a.ts').waitFor();
  // Credentials that cannot be read are said where they are, not over the changes.
  assert.equal(await scm.getByRole('alert').filter({ visible: true }).count(), 0);
  await scm.locator('summary').filter({ hasText: 'credentials' }).click();
  await scm.getByRole('alert').filter({ hasText: 'cannot be reached right now' }).waitFor();
  const commit = scm.getByRole('button', { name: 'Commit', exact: true });
  await scm.getByRole('textbox', { name: 'Commit message' }).fill('First');
  assert.equal(await commit.isDisabled(), true, 'nothing is staged yet');
  await scm.getByRole('button', { name: 'Stage all' }).click();
  await page.waitForFunction(() => !document.querySelector('.scm-commit .btn-primary').disabled);
  // A click beside the dialog does not throw the message away.
  await page.mouse.click(5, 5);
  // A refused commit is said in view, however far the list has been scrolled.
  refuse = true;
  await commit.click();
  const refused = scm.getByRole('alert').filter({ hasText: 'hook said no' });
  await refused.waitFor();
  assert.equal(await refused.evaluate(el => !!el.closest('.modal-body')), false);
  refuse = false; posts.pop();
  await commit.click();
  await scm.getByText('Committed').waitFor();
  assert.deepEqual(posts, [['/git/stage', { paths: ['a.ts', 'b.ts'], ...target }], ['/git/commit', { message: 'First', ...target }]]);
  posts.length = 0;

  // Unstaging a rename puts both names back, or the old one stays deleted.
  git.changes = [change('new.ts', 'R ', { staged: true, orig_path: 'old.ts' })];
  await scm.getByRole('button', { name: 'Refresh' }).click();
  await scm.getByRole('button', { name: 'Unstage', exact: true }).click();
  await page.waitForFunction(() => !document.querySelector('.scm-row-action')?.disabled);
  assert.deepEqual(posts.splice(0), [['/git/unstage', { paths: ['old.ts', 'new.ts'], ...target }]]);

  // A stale panel may never retry Commit against a different checkout.
  const message = scm.getByRole('textbox', { name: 'Commit message' });
  await message.fill('For shop-web only');
  git.root = git.working_dir = '/work/gateway';
  git.changes = [change('gateway.ts', 'A ', { staged: true })];
  await commit.click();
  await scm.getByRole('alert').filter({ hasText: 'Check the directory before continuing' }).waitFor();
  await scm.getByText('gateway.ts').waitFor();
  assert.equal(await scm.locator('.modal-sub').textContent(), '/work/gateway');
  assert.equal(await message.inputValue(), '', 'the old draft cannot be committed to the new repository');
  assert.deepEqual(posts.splice(0), [['/git/commit', { message: 'For shop-web only', ...target }]]);

  // Two accounts on one host are two rows, and only the chosen one is removed.
  const accounts = ['jo', 'ci'].map(username => ({ scheme: 'https', host: 'git.example', username }));
  const removed = [];
  await page.route('**/git/credentials*', route => route.fulfill({ json: { success: true, credentials: accounts } }));
  await page.route('**/git/credentials/*', route => {
    const url = new URL(route.request().url());
    removed.push([route.request().method(), url.pathname, url.searchParams.get('username')]);
    accounts.pop();
    return route.fulfill({ json: { success: true, removed: true } });
  });
  const openScm = async () => { await page.getByRole('button', { name: 'Source control' }).first().click(); await scm.waitFor(); };
  await scm.getByRole('button', { name: 'Close' }).click();
  await openScm();
  await scm.locator('summary').filter({ hasText: 'credentials' }).click();
  const row = scm.locator('.scm-row').filter({ hasText: 'git.example' });
  await row.filter({ hasText: 'ci' }).getByRole('button', { name: 'Remove' }).click();
  await row.filter({ hasText: 'ci' }).waitFor({ state: 'detached' });
  assert.deepEqual(removed, [['DELETE', '/git/credentials/git.example', 'ci']]);
  assert.equal(await row.count(), 1);

  // A clone that ends after its dialog was closed does not move the page.
  let cloned;
  git.repo = false;
  git.root = null;
  await page.route('**/git/clone', async route => {
    assert.deepEqual(route.request().postDataJSON(), {
      url: 'https://git.example/copy.git', session_id: 's1', expected_working_dir: '/work/gateway',
    });
    await new Promise(resolve => { cloned = resolve; });
    return route.fulfill({ json: { root: '/work/copy', output: '' } });
  });
  await scm.getByRole('button', { name: 'Close' }).click();
  await openScm();
  await scm.getByRole('textbox', { name: 'Repository URL' }).fill('https://git.example/copy.git');
  await scm.getByRole('button', { name: 'Clone repository' }).click();
  while (!cloned) await page.waitForTimeout(20);
  await scm.getByRole('button', { name: 'Close' }).click();
  await scm.waitFor({ state: 'detached' });
  cloned();
  await page.getByText('Cloned into /work/copy').waitFor();
  assert.deepEqual(posts, [], 'the directory was not switched');

  // The daemon has moved: the page follows, even if listing the workspace fails.
  move = { success: true, message: '', current_dir: '/work/gateway', project_hash: 'gateway', session_id: 's4' };
  await page.route('**/projects/gateway', route => route.request().method() === 'PATCH' ? route.fulfill({ status: 500, json: { error: 'disk full' } }) : route.fallback());
  await page.getByRole('button', { name: 'Add workspace', exact: true }).click();
  await path.fill('/work/gateway');
  await cwd.getByRole('button', { name: 'Open this directory' }).click();
  await cwd.waitFor({ state: 'detached' });
  await page.waitForFunction(() => new URL(location.href).searchParams.get('session') === 's4');
  assert.deepEqual(errors, []);
  console.log('Working directory, source control and refusal wording passed');
} finally { await browser.close(); fixture.close(); }
