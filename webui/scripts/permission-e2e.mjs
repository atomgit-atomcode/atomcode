// Real approval component and HTTP payloads; no daemon, provider or project writes.
import assert from 'node:assert/strict';
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'vite';
import { fileURLToPath } from 'node:url';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
let browser;
try {
  await server.listen();
  browser = await e2eLaunch({ executablePath: process.env.PERMISSION_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await browser.newPage({ viewport: { width: 900, height: 850 } });
  const errors = [];
  const submitted = [];
  let accepted;
  page.on('pageerror', (error) => errors.push(error.message));
  await page.route('**/live/permission', async (route) => {
    submitted.push(route.request().postDataJSON());
    await route.fulfill({ json: { accepted: true } });
  });
  await page.route('**/chat/permission', async (route) => {
    submitted.push(route.request().postDataJSON());
    await route.fulfill({ contentType: 'application/json', body: JSON.stringify({ success: accepted }) });
  });
  await page.route('**/__permission-test', async (route) => route.fulfill({ contentType: 'text/html', body: await server.transformIndexHtml('/__permission-test', `<!doctype html><html><head><meta name="viewport" content="width=device-width, initial-scale=1"></head><body><div id="root" style="max-width:760px;margin:24px auto;padding:12px"></div><script type="module">
    import { h, render } from 'preact';
    import { SettingsProvider } from '/src/settings.tsx';
    import { postLivePermission } from '/src/api.ts';
    import { PermissionCard } from '/src/components/PermissionCard.tsx';
    import { resolvePendingAfterDecision } from '/src/lib/pendingPermission.ts';
    import '/src/styles/theme.css';import '/src/styles/app.css';
    localStorage.setItem('atomcode.lang', 'en');
    window.resolved=[];
    const draw = () => { const req=window.current; render(h(SettingsProvider, null, req && h(PermissionCard, { key:req.approval_id ?? req.call_id, req,
      onDecide:req.live ? async (decision, tool, command) => (await postLivePermission(decision, tool, req.call_id, req.approval_id, req.session_id, command)).accepted : undefined,
      onDone:()=>{window.resolved.push(req.call_id);window.current=resolvePendingAfterDecision(window.current,req.call_id,req.approval_id);draw();} })),document.getElementById('root')); };
    window.mountPermission=(req)=>{window.current=req;draw();};
  </script></body></html>`) }));
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__permission-test`);
  await page.waitForFunction(() => typeof window.mountPermission === 'function');
  const request = { session_id: 'session', tool_name: 'bash', call_id: 'call-1', arguments: { command: 'rm -rf scratch' }, reason: 'Recursive removal requires approval. No allow rule covers rm -rf scratch.', project_rule: { rule: 'Bash(rm -rf scratch)', file: '/workspace/.atomcode/settings.local.json' } };
  await page.evaluate((req) => window.mountPermission(req), request);
  await page.getByText(request.reason, { exact: true }).waitFor();
  await page.getByText('Matches this exact command; saved rules apply after reload or in a new session.', { exact: true }).waitFor();
  await page.screenshot({ path: '/tmp/atomcode-project-approval-wide.png', fullPage: true });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.screenshot({ path: '/tmp/atomcode-project-approval-narrow.png', fullPage: true });
  const save = page.getByRole('button', { name: 'Approve and save exact project rule', exact: true });
  const box = await save.boundingBox();
  assert.ok(box && box.x >= 0 && box.x + box.width <= 390);
  await save.click();
  await page.getByText(/Invalid approval acknowledgement/).waitFor();
  assert.equal(await save.isEnabled(), true);
  accepted = false;
  await save.click();
  await page.getByText(/This approval request is no longer pending/).waitFor();
  assert.deepEqual(await page.evaluate(() => window.resolved), [], 'expired approval was not delivered');
  assert.deepEqual(submitted[0], { session_id: 'session', decision: 'allow_project', tool_name: 'bash', call_id: 'call-1' });
  assert.equal('rule' in submitted[0], false, 'the client cannot choose the saved rule');
  assert.equal(await save.count(), 0, 'expired approvals have no decision buttons');
  await page.getByRole('status').getByRole('button').click();
  await page.evaluate((req) => window.mountPermission({ ...req, call_id: 'fresh' }), request);
  accepted = true;
  await save.click();
  await page.waitForFunction(() => window.resolved.includes('fresh'));
  await page.evaluate((req) => window.mountPermission({ ...req, call_id: 'call-2', project_rule: undefined }), request);
  assert.equal(await page.getByRole('button', { name: 'Approve and save exact project rule', exact: true }).count(), 0, 'unoffered persistence is hidden');
  const edit = page.getByRole('button', { name: 'Edit command', exact: true });
  assert.equal(await edit.count(), 0, 'an older host never offers an edit');
  for (const live of [false, true]) {
    const id = live ? 'live-edit' : 'chat-edit';
    const proposed = { ...request, call_id: id, approval_id: 'token-' + id, can_edit_command: true, live,
      arguments: JSON.stringify({ command: 'echo first', timeout: 3 }) };
    await page.evaluate(req => window.mountPermission(req), proposed);
    await edit.click();
    const editor = page.getByRole('textbox', { name: 'Edit command' });
    const review = page.getByRole('button', { name: 'Review command' });
    assert.equal(await editor.inputValue(), 'echo first');
    assert.equal(await page.getByText(request.reason, { exact: true }).count(), 0);
    assert.equal(await review.isEnabled(), false);
    await editor.fill('echo a\necho b');
    assert.equal(await review.isEnabled(), false);
    await editor.press('Escape');
    await edit.click();
    assert.equal(await editor.inputValue(), 'echo first');
    await editor.fill('echo 修改');
    await review.click();
    await page.waitForFunction(id => window.resolved.includes(id), id);
    assert.deepEqual(submitted.at(-1), { session_id:'session', decision:'edit_command', tool_name:'bash', call_id:id,
      approval_id:proposed.approval_id, command:'echo 修改' });
    await page.evaluate(req => window.mountPermission(req), { ...proposed, approval_id:'review-' + id, once:true,
      arguments:{ command:'echo 修改' }, reason:'Review the edited command.', can_edit_command:false, project_rule:undefined });
    assert.equal(await edit.count(), 0);
    assert.equal(await page.getByRole('button', { name: 'Always allow' }).count(), 0);
    await page.getByText('echo 修改', { exact: true }).waitFor();
  }
  assert.deepEqual(errors, []);
  console.log('Approval browser checks passed (reason, rule preview, exact call correlation, expiry and fresh approval).');
} finally {
  await browser?.close();
  await server.close();
}
