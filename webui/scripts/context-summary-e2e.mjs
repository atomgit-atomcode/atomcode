// Real app, synthetic native SSE. No provider or user session is accessed.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const id = 'ctx-test';
const meta = { id, name: 'Context summary', working_dir: '/fixture', project_hash: 'fixture', created_at: 1700000000, updated_at: 1700000001, message_count: 2 };
const messages = [{ role: 'user', content: 'Check the resource boundary' }, { role: 'assistant', content: 'The resource read boundary is ready.' }];
const clients = new Set();
let baseline = 3;
let replayCompression = false;
let replayDrafts = [];
const actions = [];
const snapshot = () => ({ type: 'snapshot', session_id: id, session_name: meta.name, project_hash: 'fixture', working_dir: '/fixture', provider: 'fixture', model: 'fixture', mode: 'build', summary_count: baseline, messages });
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname;
  const json = value => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(value)); };
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
    res.write(`data: ${JSON.stringify(snapshot())}\n\n`);
    res.write('data: {"type":"state","running":false}\n\n');
    if (replayDrafts.length) res.write(`data: ${JSON.stringify({type:'queue_changed',items:replayDrafts})}\n\n`);
    if (replayCompression) res.write('data: {"type":"context_compacting","active":true,"elapsed_ms":98000,"utilization":0.8}\n\n');
    clients.add(res); req.on('close', () => clients.delete(res)); return;
  }
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/config') return json({ providers: [], notifications: { enabled: false } });
  if (path === '/models') return json([{ name: 'fixture', model: 'fixture', provider: 'fixture', effort_levels: [] }]);
  if (path.startsWith('/sessions/resolve/')) return json(meta);
  if (path === '/projects/fixture/sessions/' + id) return json({ ...meta, messages, summary_count: baseline });
  if (path.endsWith('/transcript')) return json({ session_id: id, turns: [] });
  if (path === '/live/compact' || path === '/live/stop') return json({ accepted: true });
  if (path === '/live/queue/action') {
    let body = '';
    for await (const chunk of req) body += chunk;
    const action = JSON.parse(body);
    actions.push(action);
    replayDrafts = replayDrafts.filter(d => d.client_input_id !== action.client_input_id);
    emit({type:'queue_changed', items:replayDrafts});
    return json({applied:true});
  }
  if (path === '/live/message') return json({ accepted: true, disposition: 'queued', generation: 1, turn_id: 1 });
  if (path === '/live/switch_session') return json({ ok: true });
  if (path === '/live/mode') return json({ mode: 'build' });
  if (path === '/live/session') return json({ success: true, session_id: id });
  if (path === '/chat/active') return json([]);
  if (path === '/sessions' || path === '/projects/fixture/sessions') return json([meta]);
  if (path === '/projects' || path === '/skills') return json([]);
  try {
    const file = resolve(root, path === '/' ? 'index.html' : '.' + path);
    if (!file.split('\\').join('/').startsWith(root.split('\\').join('/') + '/')) throw new Error('path');
    const data = await readFile(file);
    res.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' })[extname(file)] ?? 'application/octet-stream'); res.end(data);
  } catch { res.writeHead(404); res.end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const base = `http://127.0.0.1:${server.address().port}`;
const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const emit = event => { for (const client of clients) client.write(`data: ${JSON.stringify(event)}\n\n`); };
const errors = [];
try {
  for (const width of [1200, 390]) {
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => { localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
    baseline = 3;
    await page.goto(base + '/?sync=1&session=' + id);
    const footer = page.locator('.input-footer');
    if (width < 600) await page.locator('.message-input').click();
    await page.getByText('The resource read boundary is ready.').waitFor();
    // The same late-join stream also restores the queue before a turn starts.
    replayDrafts = ['draft-a','draft-b'].map(client_input_id => ({
      client_input_id, text: 'Unsent ' + client_input_id + '\nsecond line', images: 1, recovered: true,
    }));
    actions.length = 0;
    await page.reload();
    if (width < 600) await page.locator('.message-input').click();
    const cards = page.locator('.queued-card');
    await cards.nth(1).getByText(/Recovered draft/).waitFor();
    assert.deepEqual(actions, []);
    await cards.first().getByRole('button', {name:'Discard'}).click();
    await cards.nth(1).waitFor({state:'detached'});
    await cards.first().getByRole('button', {name:'Send'}).click();
    await cards.first().waitFor({state:'detached'});
    assert.deepEqual(actions.map(a => [a.session_id,a.action,a.client_input_id]),
      [[id,'remove','draft-a'],[id,'steer','draft-b']]);
    const footerCount = footer.getByText(/Summarized \d+ times/);
    assert.equal(await footerCount.count(), 0);
    emit({ type: 'tokens', prompt: 420000, completion: 100, total: 420100 });
    emit({ type: 'context_compacting', active: true });
    await footer.getByText('420.1k tokens', { exact: true }).waitFor({ state: 'attached' });
    await page.getByRole('status').filter({ hasText: 'Summarizing context' }).waitFor();
    assert(!(await footer.textContent()).includes('Summarizing'));
    emit({ type: 'context_summary', count: 4, record: true });
    await page.getByText('Context summarized · #4', { exact: true }).waitFor();
    assert.equal(await footerCount.count(), 0);
    emit({ type: 'context_summary', count: 4, record: true });
    emit({ type: 'context_compacting', active: true });
    await page.getByRole('status').filter({ hasText: 'Summarizing context' }).waitFor();
    assert.equal(await page.getByText('Context summarized · #4', { exact: true }).count(), 1);
    baseline = 4;
    replayCompression = true;
    messages.push({ role: 'user', content: 'Earlier work.\n'.repeat(80) }, { role: 'assistant', content: 'Reconnected.' });
    await page.reload();
    if (width < 600) await page.locator('.message-input').click();
    await page.getByText('Reconnected.').waitFor();
    assert.equal(await footerCount.count(), 0);
    assert.equal(await page.getByText('Context summarized · #4', { exact: true }).count(), 0);
    replayCompression = false;
    messages.splice(2);
    const activity = page.locator('.conversation-activity');
    await activity.getByText('Context 80%').waitFor();
    const [minutes, seconds] = (await activity.getByRole('timer').innerText()).split(':').map(Number);
    assert(minutes * 60 + seconds >= 98, 'reconnect must preserve elapsed time');
    await page.locator('.messages-container').evaluate(el => {
      if (el.scrollHeight <= el.clientHeight) throw new Error('Expected scrollable history');
      el.scrollTop = 0;
    });
    assert(await activity.evaluate(el => {
      const box = el.getBoundingClientRect();
      return el.contains(document.elementFromPoint(box.x + 8, box.y + 8));
    }));
    const draft = page.locator('.message-input');
    await draft.fill('Continue');
    await draft.press('Enter');
    assert.equal(await draft.inputValue(), 'Continue');
    const hint = page.locator('.conversation-activity-hint');
    await hint.getByText('Send again once this finishes; your draft is kept').waitFor();
    assert(await hint.evaluate(el => el.scrollWidth <= el.clientWidth));
    assert(await page.locator('.input-turn-controls .btn-send').isDisabled());
    const stop = page.waitForRequest(req => req.url().endsWith('/live/stop'));
    await page.locator('.btn-stop').click();
    assert.equal((await stop).postDataJSON().session_id, id);
    emit({ type: 'context_compacting', active: false, stopped: true });
    await page.getByText('Compaction stopped; the history is unchanged').waitFor();
    assert.equal(await page.locator('.btn-stop').count(), 0);
    await activity.waitFor({state:'detached'});
    await hint.waitFor({state:'detached'});
    assert(await page.locator('.input-turn-controls .btn-send').isEnabled());
    emit({ type: 'state', running: true });
    await activity.getByText('Thinking…').waitFor();
    emit({ type: 'provider_retry', message: 'Retry after gateway error' });
    await activity.getByText('Retrying model request…').waitFor();
    emit({ type: 'text', content: 'Working' });
    await activity.getByText('Responding…').waitFor();
    emit({ type: 'context_compacting', active: true });
    await activity.getByRole('timer').waitFor();
    await page.locator('.btn-stop').waitFor();
    assert(await page.locator('.input-turn-controls .btn-send').isEnabled());
    const queued = page.waitForRequest(req => req.url().endsWith('/live/message'));
    await page.locator('.input-turn-controls .btn-send').click();
    const body = (await queued).postDataJSON();
    assert.equal(body.queue, true);
    assert.equal(body.message, 'Continue');
    await page.locator('.queued-card-text').filter({hasText:'Continue'}).waitFor();
    emit({ type: 'queue_changed', items: [] });
    emit({ type: 'state', running: false, stop_reason: 'stopped' });
    await activity.waitFor({state:'detached'});
    const manual = page.waitForRequest(req => req.url().endsWith('/live/compact'));
    await draft.fill('/compact ');
    await draft.press('Enter');
    assert.deepEqual((await manual).postDataJSON(), { session_id: id });
    const focused = page.waitForRequest(req => req.url().endsWith('/live/compact'));
    await draft.fill('/compact keep the parser');
    await draft.press('Enter');
    assert.deepEqual((await focused).postDataJSON(), { session_id: id, focus: 'keep the parser' });
    // Each ending of a requested one is said; the progress alone just went away.
    for (const [result, said] of [
      [{ kind: 'nothing' }, 'Nothing to compact (no savings available)'],
      [{ kind: 'done', removed: 0, before: 900, after: 200 }, 'Compacted: shortened older tool output, 900→200 tokens'],
      [{ kind: 'interrupted' }, 'Compaction was interrupted; the history is unchanged'],
    ]) {
      emit({ type: 'context_compacting', active: true });
      await activity.waitFor();
      emit({ type: 'context_compacting', active: false, result });
      await page.getByText(said, { exact: true }).waitFor();
      await activity.waitFor({ state: 'detached' });
    }
    // A late/older history response with no reading must not erase a known count.
    const unknownSnapshot = { ...snapshot() }; delete unknownSnapshot.summary_count;
    emit(unknownSnapshot);
    emit({ type: 'context_summary', count: 4, record: true });
    emit({ type: 'context_summary', count: 5, record: true });
    await page.getByText('Context summarized · #5', { exact: true }).waitFor();
    assert.equal(await page.getByText('Context summarized · #4', { exact: true }).count(), 0);
    assert.equal(await footerCount.count(), 0);
    baseline = 0;
    emit({ ...snapshot(), session_id: 'fresh-summary-fixture', messages: [] });
    await page.getByText('Context summarized · #5', { exact: true }).waitFor({ state: 'detached' });
    assert.equal(await footerCount.count(), 0);
    await page.close();
  }
  assert.deepEqual(errors, []);
  console.log('Passed: recovered draft send/discard, no footer count, live progress outside footer, replay deduplication, reconnect and fresh-session reset, at 1200/390px.');
} finally {
  await browser.close(); for (const client of clients) client.end(); await new Promise(resolve => server.close(resolve));
}
