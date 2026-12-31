// A request brought to the conversation from the automations page joins what was
// already written there, once. Real page, synthetic daemon; nothing is sent.
import assert from 'node:assert/strict';
import { e2eLaunch } from './e2e-launch.mjs';
import { startFixture } from './visual-fixture.mjs';

const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER, headless: true });
const fixture = await startFixture({});
try {
  const page = await browser.newPage({ viewport: { width: 1100, height: 760 } });
  page.setDefaultTimeout(8000);
  await page.addInitScript(() => { localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
  await page.route('**/sessions', route => route.request().method() === 'POST'
    ? route.fulfill({ json: { id: 's1', name: 's1', working_dir: '/work/shop-web', project_hash: 'shop-web', created_at: Date.now() } }) : route.fallback());
  await page.goto(`${fixture.url}/?sync=1&session=s1`);
  const input = page.locator('.message-input');
  await input.fill('/goal keep this draft');
  await page.getByRole('button', { name: 'Automations' }).first().click();
  await page.getByRole('button', { name: 'New task', exact: true }).click();
  await page.waitForFunction(() => document.querySelector('.message-input').value.length > 40);
  const value = await input.inputValue();
  assert.equal(value.split('keep this draft').length - 1, 1, value);
  assert.match(value, /^\/goal keep this draft\n\n/);
  console.log('A brought-in request joins the draft once');
} finally { await browser.close(); fixture.close(); }
