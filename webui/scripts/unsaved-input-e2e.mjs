// What a person typed is not lost: refused sends, half-filled forms, a commit
// message, a new chat that is still being created. Real page, synthetic daemon.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { e2eLaunch } from './e2e-launch.mjs';
import { startFixture } from './visual-fixture.mjs';

const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER, headless: true });
const fixture = await startFixture({});
const errors = [];
const until = async (ready, what) => { for (let i = 0; i < 200; i++) { if (await ready()) return; await new Promise(done => setTimeout(done, 25)); } throw new Error(`timed out: ${what}`); };
async function open(path, prepare) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(8000);
  page.on('pageerror', e => errors.push(e.message));
  page.on('dialog', d => { errors.push(`browser dialog: ${d.message()}`); void d.dismiss(); });
  await page.addInitScript(() => { localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
  await prepare?.(page);
  await page.goto(fixture.url + path);
  await page.locator('.message-input').waitFor();
  const question = page.locator('.question-seat');
  return { page, input: page.locator('.message-input'), question,
    keep: async () => { await question.getByRole('button', { name: 'Keep editing' }).last().click(); await question.waitFor({ state: 'detached' }); },
    drop: async () => { await question.getByRole('button', { name: 'Discard changes' }).click(); await question.waitFor({ state: 'detached' }); } };
}
try {
  { // A synced send the daemon refuses comes back to the composer.
    const sent = [];
    const { page, input } = await open('/?sync=1&session=s1', page => page.route('**/live/message', route => {
      const body = route.request().postDataJSON(); sent.push(body);
      return route.fulfill({ json: body.queue ? { accepted: true, disposition: 'queued', generation: 1, turn_id: 1 } : { accepted: false, error: 'the session is open elsewhere' } });
    }));
    await page.locator('.turn-process-toggle').first().waitFor();
    await input.fill('A long and careful question');
    await input.press('Enter');
    await page.getByText('the session is open elsewhere').first().waitFor();
    assert.equal(await input.inputValue(), 'A long and careful question');
    // While a turn runs, /review waits in the queue people can see.
    await input.fill('');
    fixture.emit({ type: 'user', text: 'Go' }); fixture.emit({ type: 'state', running: true });
    await page.locator('.btn-stop').waitFor();
    sent.length = 0;
    await input.fill('/review'); await page.keyboard.press('Escape'); await input.press('Enter');
    await until(() => sent.length, '/review was sent');
    assert.equal(sent[0].queue, true);
    await page.locator('.queued-card').first().waitFor();
    await page.close();
  }
  { // Messages queued behind a running turn are not lost with the conversation left.
    const { page, input } = await open('/?session=s1', async page => {
      await page.route('**/chat/active', route => route.fulfill({ json: [] }));
      await page.route('**/chat', () => { /* the turn goes on */ });
      await page.route('**/sessions', route => route.request().method() === 'POST'
        ? route.fulfill({ status: 201, json: { id: 'next', name: 'next', working_dir: '/work/shop-web', project_hash: 'shop-web', created_at: 1 } })
        : route.fallback());
    });
    await page.locator('.turn-process-toggle').first().waitFor();
    await input.fill('Start the long task'); await input.press('Enter');
    await page.locator('.btn-stop').waitFor();
    for (const text of ['then run the tests', 'then update the changelog']) { await input.fill(text); await input.press('Enter'); }
    await until(async () => await page.locator('.queued-card').count() === 2, 'both messages queued');
    await page.getByRole('button', { name: 'New chat', exact: true }).first().click();
    await until(async () => new URL(page.url()).searchParams.get('session') === 'next', 'the new chat');
    assert.equal(await input.inputValue(), 'then run the tests\nthen update the changelog');
    await page.getByText('Messages queued in the last conversation were not sent').waitFor();
    assert.equal(await page.locator('.queued-card').count(), 0);
    await page.close();
  }
  { // A new chat still being created does not replace the one chosen since.
    const waiting = [];
    let refuse = false;
    const { page } = await open('/?session=s1', page => page.route('**/sessions', async route => {
      if (route.request().method() !== 'POST') return route.fallback();
      if (refuse) return route.fulfill({ status: 500, json: { error: 'disk full' } });
      await new Promise(answer => waiting.push(answer));
      return route.fulfill({ status: 201, json: { id: 'late', name: 'late', working_dir: '/work/shop-web', project_hash: 'shop-web', created_at: 1 } });
    }));
    const at = () => page.evaluate(() => new URL(location.href).searchParams.get('session'));
    const create = page.getByRole('button', { name: 'New chat', exact: true }).first();
    await create.click();
    await until(() => waiting.length, 'the first request');
    await page.locator('.session-item-main').filter({ hasText: '给订单接口补上分页' }).click();
    await until(async () => await at() === 's2', 'the chosen session');
    const answered = page.waitForResponse(r => r.url().endsWith('/sessions') && r.request().method() === 'POST');
    waiting.pop()(); await answered; await page.waitForTimeout(200);
    assert.equal(await at(), 's2');
    // Left alone, it opens; refused, it says so.
    await create.click();
    await until(() => waiting.length, 'the second request'); waiting.pop()();
    await until(async () => await at() === 'late', 'the new chat');
    refuse = true;
    await create.click();
    await page.getByText(/Could not start a new chat: .*disk full/).waitFor();
    await page.close();
  }
  { // The skill and MCP forms ask before they are closed or left.
    const { page, question, keep, drop } = await open('/?sync=1&session=s1', async page => {
      await page.route('**/skills/installed', route => route.fulfill({ json: { writable: true, plugins: [], commands: [] } }));
      await page.route('**/mcp/status', route => route.fulfill({ json: { trusted: true, blocked: [], writable: true, user_servers: [], servers: [] } }));
    });
    const side = name => page.locator('.sidebar-action').filter({ hasText: name });
    const form = page.locator('.cap-editor');
    await side('Skills').click();
    await page.getByRole('button', { name: 'Add skill' }).first().click();
    await form.locator('[name=name]').press('Escape');
    await form.waitFor({ state: 'detached' });
    assert.equal(await question.count(), 0, 'an empty form just closes');
    await page.getByRole('button', { name: 'Add skill' }).first().click();
    const body = form.locator('[name=body]');
    await body.fill('Check the tests first');
    await body.press('Escape'); await keep();
    await page.locator('.capability-close').click(); await keep();
    await side('MCP').click(); await keep();
    assert.equal(await body.inputValue(), 'Check the tests first');
    await side('MCP').click(); await drop();
    await page.getByRole('button', { name: 'Import JSON' }).click();
    await form.locator('[name=config]').fill('{"mcpServers":{}}');
    await page.locator('.capability-close').click(); await drop();
    await page.locator('.capability-page').waitFor({ state: 'detached' });
    await page.close();
  }
  { // One half-filled provider form is not swapped for another.
    const { page } = await open('/?sync=1&session=s1');
    await page.locator('.sidebar-settings-btn').first().click();
    await page.locator('.settings-nav').getByRole('button', { name: 'Models', exact: true }).click();
    const card = name => page.locator('.account-card').filter({ hasText: name });
    const edit = name => card(name).locator('.provider-card-actions').getByRole('button', { name: 'Edit' });
    const leaving = page.getByRole('dialog', { name: 'Discard unsaved changes?' });
    const stay = async () => { await leaving.getByRole('button', { name: 'Keep editing' }).last().click(); await leaving.waitFor({ state: 'detached' }); };
    await edit('my-gateway').click();
    await edit('Alibaba').click();
    assert.equal(await leaving.count(), 0, 'nothing was changed yet');
    const address = card('Alibaba').getByRole('textbox', { name: 'Base URL' });
    await address.fill('https://changed.example/v1');
    await edit('my-gateway').click(); await stay();
    await edit('Alibaba').click(); await stay();
    await page.locator('.model-provider-add').click(); await stay();
    assert.equal(await address.inputValue(), 'https://changed.example/v1');
    await edit('my-gateway').click();
    await leaving.getByRole('button', { name: 'Discard changes' }).click();
    await card('my-gateway').locator('.inline-editor').waitFor();
    assert.equal(await address.count(), 0);
    // A choice made with a button counts too.
    await card('my-gateway').locator('.account-model-actions .link-btn').first().click();
    const model = card('my-gateway').locator('.inline-editor');
    await model.locator('.custom-select-trigger').first().click();
    await model.locator('.custom-select-option').last().click();
    await edit('Alibaba').click(); await stay();
    await page.close();
  }
  { // The commit message outlives its tab, and an untouched edit follows the file.
    let content = 'first\n';
    const { page } = await open('/?sync=1&session=s1', async page => {
      await page.route('**/workbench/text?*', route => route.fulfill({ json: { content, revision: content } }));
      await page.route('**/workbench/preview?*', route => route.fulfill({ contentType: 'text/plain', body: content }));
    });
    await page.locator('.workbench-toggle').click();
    const views = page.locator('.workbench nav');
    const git = views.getByRole('button', { name: 'Git', exact: true });
    const files = views.getByRole('button', { name: 'Files', exact: true });
    await git.click();
    const message = page.getByRole('textbox', { name: 'Commit message' });
    await message.fill('Explain the change');
    await files.click();
    await page.locator('.workbench-tree').getByRole('button', { name: 'README.md' }).click();
    const mode = name => page.locator('.workbench-file-mode').getByRole('button', { name, exact: true });
    await mode('Edit').click();
    const text = page.locator('.workbench-editor textarea');
    await until(async () => await text.inputValue() === 'first\n', 'the file to edit');
    content = 'second\n';
    await page.locator('.workbench-file-mode button').first().click();
    await page.locator('.workbench-preview').getByText('second').waitFor();
    await mode('Edit').click();
    await until(async () => await text.inputValue() === 'second\n', 'the newer file');
    // A draft with changes stays as it is.
    await text.fill('mine\n'); content = 'third\n';
    await page.locator('.workbench-file-mode button').first().click();
    await page.locator('.workbench-preview').getByText('mine').waitFor();
    await mode('Edit').click(); await page.waitForTimeout(200);
    assert.equal(await text.inputValue(), 'mine\n');
    await git.click();
    assert.equal(await message.inputValue(), 'Explain the change');
    await page.close();
  }
  { // A terminal says when it cannot be read until it can, and what input was lost until more is typed.
    let reads = true, writes = true; const typed = [], lost = [];
    const { page } = await open('/?sync=1&session=s1', page => page.route('**/workbench/terminals**', async route => {
      const request = route.request(), body = request.method() === 'GET' ? {} : request.postDataJSON();
      if (new URL(request.url()).pathname === '/workbench/terminals') return route.fulfill({ json: request.method() === 'GET' ? [] : { id: 't1' } });
      if (request.method() === 'GET') return reads ? route.fulfill({ json: { bytes: [], offset: 0, truncated: false, finished: false, exit_code: null } }) : route.fulfill({ status: 502, json: { error: 'relay away' } });
      if (body.input) (writes ? typed : lost).push(body.input);
      if (!writes) return route.fulfill({ status: 502, json: { error: 'input lost' } });
      return route.fulfill({ json: {} });
    }));
    await page.locator('.workbench-toggle').click();
    await page.locator('.workbench-home-options').getByRole('button', { name: 'New terminal' }).click();
    const host = page.locator('.workbench-terminal textarea'), alert = page.locator('.workbench-terminal').getByRole('alert');
    await host.waitFor({ state: 'attached' });
    reads = false; await alert.filter({ hasText: 'relay away' }).waitFor();
    reads = true; await alert.waitFor({ state: 'detached' });
    const paste = text => host.evaluate((el, text) => {
      const data = new DataTransfer(); data.setData('text/plain', text);
      el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }));
    }, text);
    await paste('x'.repeat(16385));
    await alert.filter({ hasText: '16 KiB' }).waitFor(); await page.waitForTimeout(800);
    assert.equal(await alert.count(), 1, 'reading and resizing do not hide a refused paste');
    await host.focus(); await page.keyboard.type('a');
    await alert.waitFor({ state: 'detached' });
    writes = false; await page.keyboard.type('b'); await until(() => lost.length, 'b was sent'); await alert.filter({ hasText: 'input lost' }).waitFor();
    writes = true; await page.keyboard.type('c'); await alert.waitFor({ state: 'detached' });
    assert.deepEqual([typed, lost], [['a', 'c'], ['b']], 'lost input is not sent again');
    await page.close();
  }
  // Queued messages come back when the turn cannot be stopped, or another one is running.
  for (const end of ['stop fails', 'session is busy']) {
    let finish;
    const chat = createServer((req, res) => {
      res.setHeader('Access-Control-Allow-Origin', '*'); res.setHeader('Access-Control-Allow-Headers', '*');
      if (req.method === 'OPTIONS') return res.end();
      if (finish) { res.writeHead(409, { 'Content-Type': 'application/json' }); return res.end('{"error":"busy","code":"session_busy"}'); }
      res.writeHead(200, { 'Content-Type': 'text/event-stream' });
      res.write('data: {"type":"turn_started"}\n\ndata: {"type":"text","content":"Working on it"}\n\n');
      finish = () => res.end('data: {"type":"done","tokens":0,"tool_calls":0,"session_id":"s1","stop_reason":"completed"}\n\n');
    });
    await new Promise(done => chat.listen(0, '127.0.0.1', done));
    try {
      const { page, input } = await open('/?session=s1', async page => {
        await page.addInitScript(port => {
          const real = window.fetch;
          window.fetch = (target, init) => new URL(target.url ?? target, location.href).pathname === '/chat'
            ? real(`http://127.0.0.1:${port}/`, { method: 'POST', signal: init?.signal }) : real(target, init);
        }, chat.address().port);
        await page.route('**/chat/stop', route => route.fulfill({ status: 500, json: { error: 'cannot stop' } }));
      });
      const send = async text => { await input.fill(text); await input.press('Enter'); };
      await send('Go'); await page.getByText('Working on it').waitFor();
      await send('one'); await send('two');
      if (end === 'stop fails') await page.locator('.btn-stop').click(); else finish();
      await until(async () => await input.inputValue() === 'one\ntwo', `the queue in the composer when ${end}`);
      await page.close();
    } finally { chat.closeAllConnections(); chat.close(); }
  }
  assert.deepEqual(errors, []);
  console.log('Refused sends, open forms, commit messages, late new chats and queued messages keep what was typed');
} finally { await browser.close(); fixture.close(); }
