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
  const posts = []; let refuse = false;
  const change = (path, status, flags) => ({ path, status, staged: false, unstaged: false, untracked: false, conflicted: false, ...flags });
  const git = { repo: true, root: '/work/shop-web', branch: 'main', upstream: '', ahead: 0, behind: 0, has_commits: true, remotes: [],
    changes: [change('a.ts', ' M', { unstaged: true }), change('b.ts', '??', { unstaged: true, untracked: true })] };
  await page.route('**/fs/list*', route => {
    const path = new URL(route.request().url()).searchParams.get('path');
    return path === '/gone' ? route.fulfill({ status: 404, body: '' }) : route.fulfill({ json: { path, parent: '/', dirs: ['src'], files: [], os: 'linux' } });
  });
  await page.route('**/cd', route => { posts.push(['cd', route.request().postDataJSON().path]); return route.fulfill({ json: { success: false, message: 'Held by the test', current_dir: '/work/shop-web' } }); });
  await page.route('**/git/**', route => {
    const name = new URL(route.request().url()).pathname;
    if (name === '/git/status') return route.fulfill({ json: git });
    if (name === '/git/credentials') return route.fulfill({ status: 502, contentType: 'text/html', body: '<html>proxy</html>' });
    posts.push([name, route.request().postDataJSON()]);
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
  assert.deepEqual(posts, [['/git/stage', { paths: ['a.ts', 'b.ts'] }], ['/git/commit', { message: 'First' }]]);
  assert.deepEqual(errors, []);
  console.log('Working directory, source control and refusal wording passed');
} finally { await browser.close(); fixture.close(); }
