// Real app, synthetic native SSE. No provider or user session is accessed.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const id = 'context-summary-fixture';
const meta = { id, name: 'Context summary', working_dir: '/fixture', project_hash: 'fixture', created_at: 1700000000, updated_at: 1700000001, message_count: 2 };
const specificationText = 'MUST NOT change public API\r\nconst exact = 42;';
const messages = [{ role: 'user', content: specificationText, source_seq:12, task_spec_pinned:false, created_at:1700000000000 }, { role: 'assistant', content: 'The resource read boundary is ready.' }];
const other = { ...meta, id: 'browse-fixture', name: 'Other conversation' };
const third = { ...meta, id: 'slow-browse-fixture', name: 'Slow historical conversation with a long title for layout coverage' };
let releaseSlowHistory = null;
let switchRejection = null;
let switches = 0;
let creates = 0;
// Who holds the watched session, as GET …/activity answers it.
let holder = {activity:null, opens_in_place:false};
let pagedBrowse = false;
let failOlder = false;
let refreshOnConnect = true;
let specificationPinned = false;
const patchUploads = [];
let patchReplyMode = 'ok';
const pendingPatchReplies = [];
const patchReference = JSON.stringify({artifact_id:'f'.repeat(64), patch_sha256:'a'.repeat(64), file_paths:['unicode file.txt']});
const terminalRequests = [];
const clients = new Set();
let baseline = 3;
const snapshot = () => ({ type: 'snapshot', session_id: id, session_name: meta.name, project_hash: 'fixture', working_dir: '/fixture', provider: 'fixture', model: 'fixture', mode: 'build', summary_count: baseline, messages });
const server = createServer(async (req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname;
  const json = value => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(value)); };
  if (path === '/live/spec') {
    let body='';for await (const chunk of req) body+=chunk;
    const input=JSON.parse(body);assert.equal(input.session_id,id);
    if(input.args==='pin 12'){specificationPinned=true;messages[0].task_spec_pinned=true;}
    if(input.args==='unpin 12'){specificationPinned=false;messages[0].task_spec_pinned=false;}
    if(input.args.startsWith('pin ')||input.args.startsWith('unpin '))return json({seq:12,pinned:specificationPinned});
    if(input.args==='show 12')return json({seq:12,text:specificationText,pinned:specificationPinned,bytes:specificationText.length,pinned_bytes:specificationPinned?specificationText.length:0,budget_bytes:8192});
    return json({session_id:id,items:[{seq:12,turn:2,at:1700000000000,bytes:specificationText.length,preview:specificationText,pinned:specificationPinned}],pinned_bytes:specificationPinned?specificationText.length:0,budget_bytes:8192});
  }
  if (path === '/live/patch') {
    const chunks = []; for await (const chunk of req) chunks.push(chunk);
    patchUploads.push({session:new URL(req.url, 'http://localhost').searchParams.get('session_id'), bytes:Buffer.concat(chunks)});
    if (patchReplyMode === 'fail') { res.statusCode = 409; return json({error:'Fixture import refused'}); }
    if (patchReplyMode === 'hold') { pendingPatchReplies.push(() => json({reference:patchReference})); return; }
    return json({reference:patchReference});
  }
  if (path === '/workbench/terminals' && req.method === 'POST') {
    let body = ''; for await (const chunk of req) body += chunk;
    terminalRequests.push(JSON.parse(body));
    res.statusCode = 403; return json({error:'Terminal creation denied for fixture'});
  }
  if (path.startsWith('/workbench/')) return json([]);
  if (path === '/live/permission') return json({accepted:true});
  if (path.endsWith('/activity')) return json(holder);
  if (path === '/live/switch_session') {
    switches++;
    let body=''; for await(const chunk of req)body+=chunk;
    if(switchRejection && JSON.parse(body).session_id!==id) return json(switchRejection);
    return json({ok:true,moved_from:id});
  }
  if (path === '/projects/fixture/sessions/' + other.id && pagedBrowse && new URL(req.url,'http://localhost').searchParams.has('before')) {
    if (failOlder) {failOlder=false; res.statusCode=503; return json({error:'temporary history failure'});}
    return json({...other,messages:[
      {role:'user',content:'Older tool request',created_at:1699999990000},
      {role:'assistant',content:'Inspecting the older file.',tool_calls:[{id:'old-tool',name:'bash',arguments:'{"command":"pwd"}'}]},
      {role:'tool',tool_result:{call_id:'old-tool',success:true,summary:'Older tool output'}},
      {role:'assistant',content:'Older tool answer',created_at:1699999991000}
    ]});
  }
  if (path === '/projects/fixture/sessions/' + other.id) return json({ ...other,
    ...(pagedBrowse ? {history_older:{session:other.id,before:4,digest:'fixture'}} : {}), messages: [
    {role:'user', content:'Earlier historical question', created_at:1700000000000},
    {role:'assistant', content:'## Original heading\n\n'+('Earlier paragraph with **bold** and `code`.\n\n'.repeat(24)), created_at:1700000001000},
    {role:'user', content:'Historical question', ...(pagedBrowse ? {} : {created_at:1700000002000})},
    ...(pagedBrowse ? [
      {role:'assistant',content:'Inspecting the recent file.',tool_calls:[{id:'recent-tool',name:'bash',arguments:'{"command":"pwd"}'}]},
      {role:'tool',tool_result:{call_id:'recent-tool',success:true,summary:'Recent tool output'}}
    ] : []),
    {role:'assistant', content:'Historical answer', created_at:1700000003000}
  ] });
  if (path === '/projects/fixture/sessions/' + third.id) { releaseSlowHistory = () => json({ ...third, messages: [{role:'user',content:'Stale slow history'}] }); return; }
  if (path === '/live') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
    res.write(`data: ${JSON.stringify(snapshot())}\n\n`);
    res.write('data: {"type":"state","running":false}\n\n');
    // Reconnect snapshot replaces an in-flight history load before active discovery resolves.
    const refresh = refreshOnConnect ? setTimeout(() => res.write(`data: ${JSON.stringify(snapshot())}\n\n`), 80) : undefined;
    refreshOnConnect = false;
    clients.add(res); req.on('close', () => { clearTimeout(refresh); clients.delete(res); }); return;
  }
  if (path === '/project') return json({ working_dir: '/fixture', project_hash: 'fixture' });
  if (path === '/config') return json({ providers: [], notifications: { enabled: false } });
  if (path === '/models') return json([{ name: 'fixture', model: 'fixture', provider: 'fixture', effort_levels: [] }]);
  if (path.startsWith('/sessions/resolve/')) return json([meta,other,third].find(session=>session.id===path.split('/').pop())??meta);
  if (path === '/projects/fixture/sessions/' + id) return json({ ...meta, messages, summary_count: baseline });
  if (path.endsWith('/transcript')) return json({ session_id: id, turns: [] });
  if (path === '/live/mode') return json({ mode: 'build' });
  if (path === '/live/session') return json({ success: true, session_id: id });
  if (path === '/chat/active') { setTimeout(() => json([]), 200); return; }
  if (path === '/sessions' && req.method === 'POST') { creates++; res.statusCode = 503; return json('fixture refuses'); }
  if (path === '/sessions' || path === '/projects/fixture/sessions') return json([meta, other, third]);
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
  await page.addInitScript(() => { localStorage.setItem('atomcode.sidebar.view.v1', 'flat'); localStorage.setItem('atomcode.lang', 'en'); localStorage.setItem('atomcode.onboarding.done', '1'); });
  await page.goto(base + '/?sync=1&session=context-summary');
  await page.locator('.message-input').waitFor();
  await page.waitForTimeout(1000);
  assert(clients.size > 0);
  await page.locator('.message-input').fill('composer remains available after snapshot');
  assert.equal(await page.locator('.btn-send').isEnabled(), true);
  await page.locator('.message-input').fill('');
  if (width === 1200) {
    const sidebar = page.locator('.session-list');
    const handle = page.locator('.sidebar-resize-handle');
    const sidebarWidth = async () => Math.round((await sidebar.boundingBox()).width);
    const drag = async delta => {
      const box = await handle.boundingBox();
      await page.mouse.move(box.x + box.width / 2, box.y + 100);
      await page.mouse.down();
      await page.mouse.move(box.x + box.width / 2 + delta, box.y + 100);
      await page.mouse.up();
    };
    assert.equal(await sidebarWidth(), 280, 'untouched desktop keeps responsive CSS');
    await page.setViewportSize({width:2000,height:900});
    assert.equal(await sidebarWidth(), 320, 'default follows viewport changes');
    await page.setViewportSize({width:1200,height:900});
    await drag(100);
    await page.waitForFunction(() => localStorage.getItem('atomcode-sidebar-width') === '380');
    assert.equal(await sidebarWidth(), 380, 'drag starts at the current edge without jumping');
    await page.reload();
    await page.locator('.message-input').waitFor();
    assert.equal(await sidebarWidth(), 380, 'saved width survives reload');
    await drag(1000);
    assert.equal(await sidebarWidth(), 420, 'drag cannot exceed 35% of the viewport');
    await page.setViewportSize({width:900,height:900});
    assert.equal(await sidebarWidth(), 315, 'stored width is capped when the window shrinks');
    await page.setViewportSize({width:2000,height:900});
    assert.equal(await sidebarWidth(), 420, 'growing the window restores the preferred width');
    await drag(1000);
    assert.equal(await sidebarWidth(), 500, 'large windows retain the absolute maximum');
    await page.setViewportSize({width:1200,height:900});
    assert.equal(await sidebarWidth(), 420);
    await drag(-260);
    assert.equal(await sidebarWidth(), 180, 'above the collapse threshold the minimum remains expanded');
    await drag(200);
    assert.equal(await sidebarWidth(), 380);
    const collapseBox = await handle.boundingBox();
    await page.mouse.move(collapseBox.x + 3, collapseBox.y + 100);
    await page.mouse.down();
    await page.mouse.move(collapseBox.x - 187, collapseBox.y + 100);
    await page.waitForFunction(() => document.querySelector('.session-list')?.getBoundingClientRect().width === 190);
    await page.mouse.move(collapseBox.x - 247, collapseBox.y + 100);
    await page.mouse.up();
    await page.waitForFunction(() => document.querySelector('.session-list')?.classList.contains('collapsed'));
    assert.equal(await sidebarWidth(), 52, 'dragging below 140px collapses to the icon rail');
    assert.equal(await page.evaluate(() => document.body.style.userSelect), '', 'auto-collapse ends the drag');
    assert.equal(await page.evaluate(() => localStorage.getItem('atomcode-sidebar-width')), '380', 'collapse preserves the width from before the gesture');
    await page.locator('.sidebar-rail .rail-btn').first().click();
    assert.equal(await sidebarWidth(), 380, 'expanding restores the last expanded width');
    await page.evaluate(() => { document.body.style.cursor='help'; document.body.style.userSelect='text'; });
    let box = await handle.boundingBox();
    await page.mouse.move(box.x + 3, box.y + 100);
    await page.mouse.down();
    await page.evaluate(() => window.dispatchEvent(new Event('blur')));
    assert.deepEqual(await page.evaluate(() => [document.body.style.cursor,document.body.style.userSelect]), ['help','text']);
    await page.mouse.up();
    await page.evaluate(() => { document.body.style.cursor=''; document.body.style.userSelect=''; });
    box = await handle.boundingBox();
    await page.mouse.move(box.x + 3, box.y + 100);
    await page.mouse.down();
    await page.locator('.sidebar-collapse-btn').evaluate(button => button.click());
    await page.waitForFunction(() => document.body.style.userSelect !== 'none');
    assert.equal(await handle.count(), 0, 'collapsed rail has no drag handle');
    await page.mouse.up();
    await page.locator('.sidebar-rail .rail-btn').first().click();
    await page.evaluate(() => localStorage.removeItem('atomcode-sidebar-width'));
    await page.reload();
    await page.locator('.message-input').waitFor();
    await page.waitForTimeout(200);
  } else {
    assert.equal(await page.locator('.sidebar-resize-handle').isVisible(), false, 'mobile drawer has no resize handle');
  }
  emit({type:'state', running:true});
  try { await page.getByRole('img', {name:'Running', exact:true}).first().waitFor({state:'attached', timeout:5000}); } catch (e) { console.log(await page.locator('body').innerText()); throw e; }
  const before = switches;
  if (width < 600) await page.locator('.mobile-menu-btn').click();
  assert.equal(await page.locator('.session-browse-sidebar-hint').count(), 0);
  const hoverRow = page.locator('.session-item-main').filter({hasText:third.name});
  assert.equal(await hoverRow.getAttribute('title'), null, 'no competing native tooltip');
  await hoverRow.hover();
  const hoverCard = page.locator('.session-hover-card');
  await hoverCard.waitFor();
  assert.equal(await hoverCard.locator('.session-hover-card-title').textContent(), third.name);
  assert.equal(await hoverCard.locator('.session-hover-card-directory').textContent(), third.working_dir);
  const box = await hoverCard.boundingBox();
  assert(box.x >= 0 && box.x + box.width <= width && box.y >= 0 && box.y + box.height <= 900);
  await hoverCard.hover();
  await page.waitForTimeout(450);
  assert(await hoverCard.isVisible(), 'pointer can move onto the card');
  if (width === 1200) {
    await page.screenshot({path:'/tmp/atomcode-sidebar-session-hover.png'});
    await page.evaluate(() => document.documentElement.setAttribute('data-theme', 'dark'));
    await page.screenshot({path:'/tmp/atomcode-sidebar-session-hover-dark.png'});
    await page.evaluate(() => document.documentElement.setAttribute('data-theme', 'light'));
  }
  await page.keyboard.press('Escape');
  await hoverCard.waitFor({state:'hidden'});
  await hoverRow.focus();
  await hoverCard.waitFor();
  assert.equal(await hoverRow.getAttribute('aria-describedby'), await hoverCard.getAttribute('id'));
  await page.mouse.move(width - 10, 20);
  await page.waitForTimeout(180);
  assert(await hoverCard.isVisible(), 'keyboard focus keeps the description visible');
  await hoverCard.hover();
  await hoverCard.locator('.session-hover-card-title').click();
  await page.waitForTimeout(180);
  assert(await hoverCard.isVisible(), 'selecting card text does not dismiss it');
  await page.locator('.session-list-body').dispatchEvent('scroll');
  await hoverCard.waitFor({state:'hidden'});
  const liveTypography = await page.locator('.assistant-message-content').first().evaluate(el => {
    const css=getComputedStyle(el); return {font:css.fontFamily,size:css.fontSize,color:css.color};
  });
  await page.locator('.session-item-main').filter({hasText:'Other conversation'}).click();
  await page.getByText('Historical answer', {exact:true}).waitFor();
  assert.equal(switches, before);
  assert.equal(await page.locator('.message-input').count(), 0);
  assert.equal(await page.getByRole('button', {name:'Continue this session', exact:true}).count(), 0);
  await page.getByText('The task is still running', {exact:false}).waitFor();
  const openSidebar = async () => { if (width < 600) await page.locator('.mobile-menu-btn').click(); };
  await openSidebar();
  assert.equal(await page.locator('.session-browse-sidebar-hint').count(), 0);
  await page.locator('.session-item-main').filter({hasText:third.name}).click();
  await page.waitForFunction(name => document.querySelector('.session-browse-title')?.textContent === name, third.name);
  for(let attempt=0;!releaseSlowHistory&&attempt<50;attempt++)await page.waitForTimeout(20);
  assert(releaseSlowHistory, 'slow history request started');
  await openSidebar();
  await page.locator('.session-item-main').filter({hasText:other.name}).click();
  await page.getByText('Historical answer', {exact:true}).waitFor();
  releaseSlowHistory(); releaseSlowHistory=null;
  await page.waitForTimeout(100);
  assert.equal(await page.getByText('Stale slow history', {exact:true}).count(), 0);
  assert.equal(await page.locator('.session-browse-title').innerText(),other.name);
  assert.equal(switches,before,'browsing must not rebind the live session');
  assert.equal(await page.locator('.session-item.active .session-item-name').innerText(),other.name);
  const banner = await page.locator('.session-browse-notice').boundingBox();
  assert(banner.width<=width,'notice must fit the viewport');
  for(const button of await page.locator('.session-browse-actions button').all()) {
    const bounds=await button.boundingBox(); assert(bounds.x>=banner.x&&bounds.x+bounds.width<=banner.x+banner.width+1);
  }
  const scroller = page.locator('.session-chat-column .messages-container');
  const messageBounds = await scroller.boundingBox();
  assert(banner.y >= messageBounds.y + messageBounds.height - 2, 'browse notice replaces the bottom composer');
  assert(banner.y + banner.height <= 900, 'browse card stays inside viewport');
  assert.equal(await page.locator('.user-message-bubble').count(), 2, 'history retains user bubbles');
  assert.equal(await page.locator('.assistant-message-content').count(), 2, 'history uses normal assistant renderer');
  assert.deepEqual(await page.locator('.assistant-message-content').first().evaluate(el => {
    const css=getComputedStyle(el); return {font:css.fontFamily,size:css.fontSize,color:css.color};
  }), liveTypography, 'read-only history keeps normal typography');
  assert.equal(await page.locator('.timeline-inner > .markdown-body').count(), 0, 'no exported Markdown document');
  const nav = page.locator('.turn-nav-rail');
  await nav.waitFor();
  await page.waitForFunction(() => document.querySelectorAll('.turn-nav-node')[1]?.classList.contains('is-active'));
  if (width < 600) await nav.locator('.turn-nav-toggle').click();
  await nav.locator('.turn-nav-node').first().click();
  await page.waitForFunction(() => document.querySelectorAll('.turn-nav-node')[0]?.classList.contains('is-active'));
  assert(await scroller.evaluate(el => el.scrollTop < 100), 'rail navigates to first historical turn');
  await scroller.evaluate(el => {el.scrollTop=el.scrollHeight;});
  await page.waitForFunction(() => document.querySelectorAll('.turn-nav-node')[1]?.classList.contains('is-active'));
  await page.screenshot({path:`/tmp/atomcode-session-browse-${width}.png`});
  await page.evaluate(() => document.documentElement.setAttribute('data-theme','dark'));
  await page.screenshot({path:`/tmp/atomcode-session-browse-dark-${width}.png`});
  await page.evaluate(() => document.documentElement.setAttribute('data-theme','light'));

  emit({type:'text', content:' Background stream stays with A.'});
  emit({type:'permission_request', tool_name:'bash', reason:'Approval from running A', call_id:'browse-call', arguments:'{"command":"pwd"}'});
  await page.getByText('Approval from running A', {exact:true}).waitFor();
  await page.getByRole('button', {name:'Approve', exact:true}).click();
  await page.getByText('Approval from running A', {exact:true}).waitFor({state:'detached'});
  emit({type:'user_input_request', request_id:42, header:'Question from A', question:'Give your answer', mode:'text', options:[]});
  await page.getByText('Give your answer', {exact:true}).waitFor();
  const answer = page.locator('.interaction-dock-seat textarea');
  await answer.fill('Keep this answer');
  await page.getByRole('button', {name:'Return to running session', exact:true}).click();
  assert.equal(await page.locator('.interaction-dock-seat textarea').inputValue(), 'Keep this answer');
  if (width < 600) await page.locator('.mobile-menu-btn').click();
  await page.locator('.session-item-main').filter({hasText:'Other conversation'}).click();
  assert.equal(await page.locator('.interaction-dock-seat textarea').inputValue(), 'Keep this answer');
  emit({type:'user_input_resolved', request_id:42});
  await page.getByText('Give your answer', {exact:true}).waitFor({state:'detached'});
  const memberApproval = (id) => ({type:'permission_request', request_id:id, approval_id:'token-'+id,
    session_scoped:true, tool_name:'dsh_followup', reason:'Allow member turn '+id, call_id:'member-'+id, arguments:'{}'});
  // Another terminal opens the watched session meanwhile: finishing here must not take it.
  holder = {activity:'open', opens_in_place:false};
  emit(memberApproval(43));
  emit(memberApproval(44));
  await page.getByText('Allow member turn 43', {exact:true}).waitFor();
  emit({type:'state', running:false});
  await page.getByText('Allow member turn 43', {exact:true}).waitFor();
  emit({type:'permission_resolved', request_id:43});
  await page.getByText('Allow member turn 44', {exact:true}).waitFor();
  await page.getByRole('button', {name:'Approve', exact:true}).click();
  await page.getByText('Allow member turn 44', {exact:true}).waitFor({state:'detached'});
  await page.getByRole('button', {name:'Fork and continue', exact:true}).waitFor();
  await page.waitForTimeout(1500);
  assert.equal(await page.locator('.message-input').count(), 0, 'a session held elsewhere stays read-only');
  assert.equal(switches, before);
  assert.equal(await page.getByText('Historical answer', {exact:true}).count(), 1);
  await page.getByRole('button', {name:'Return to original session', exact:true}).click();
  await page.locator('.message-input').waitFor();
  await page.getByText('The resource read boundary is ready.', {exact:false}).waitFor();
  assert.equal(await page.getByText('Background stream stays with A.', {exact:false}).count(), 1);
  assert.equal(switches, before);
  holder = {activity:null, opens_in_place:false};
  await page.getByRole('button', {name:'Workspace', exact:true}).click();
  const panel = page.getByRole('complementary', {name:'Workspace panel'});
  await panel.waitFor();
  await panel.getByRole('heading', {name:'Open a tab', exact:true}).waitFor();
  assert.equal(await panel.locator('.workbench-home-options button').count(), 3);
  await panel.locator('.workbench-home-options').getByRole('button', {name:'New terminal', exact:false}).click();
  await panel.getByRole('alert').waitFor();
  assert.equal(terminalRequests.at(-1).session_id, id);
  assert.equal(await panel.locator('.workbench-home').count(), 1);
  assert.equal(await panel.locator('.workbench-home-options').getByRole('button', {name:'New terminal', exact:false}).isEnabled(), true);
  await panel.locator('.workbench-home-options').getByRole('button', {name:'Files', exact:false}).click();
  await panel.locator('.workbench-tree').waitFor();
  await panel.getByRole('button', {name:'Open a new tab', exact:true}).click();
  await panel.locator('.workbench-home-options').getByRole('button', {name:'Git', exact:false}).click();
  await panel.locator('.workbench-home').waitFor({state:'detached'});
  await panel.getByRole('button', {name:'Open a new tab', exact:true}).click();

  const layout = await page.evaluate(() => {
    const messages = document.querySelector('.session-chat-column .messages-container').getBoundingClientRect();
    const composer = document.querySelector('.session-chat-column .input-container').getBoundingClientRect();
    return {messagesRight:messages.right, composerLeft:composer.left, messagesBottom:messages.bottom, composerTop:composer.top};
  });
  const rail = await page.locator('.turn-nav-rail').boundingBox();
  assert(rail.x + rail.width <= layout.messagesRight, 'turn navigation must stay inside the chat column');
  assert(layout.composerLeft < layout.messagesRight, 'composer must share the chat column');
  assert(layout.composerTop >= layout.messagesBottom - 2, 'composer must sit below messages');
  const splitBounds = await panel.boundingBox();
  await panel.evaluate(el => { el.dataset.retainedInstance = 'yes'; });
  await page.screenshot({path:`/tmp/atomcode-workbench-split-${width}.png`});
  await page.getByRole('button', {name:'Fullscreen workspace', exact:true}).click();
  const bounds = await panel.boundingBox();
  assert.equal(bounds.x, 0); assert.equal(bounds.y, 0); assert.equal(bounds.width, width); assert.equal(bounds.height, 900);
  await page.screenshot({path:`/tmp/atomcode-workbench-home-${width}.png`});
  await page.keyboard.press('Escape');
  await page.getByRole('button', {name:'Fullscreen workspace', exact:true}).waitFor();
  assert.equal((await panel.boundingBox()).width, splitBounds.width);
  assert.equal(await panel.getAttribute('data-retained-instance'), 'yes');
  await page.getByRole('button', {name:'Fullscreen workspace', exact:true}).click();
  await page.getByRole('button', {name:'Exit workspace fullscreen', exact:true}).click();
  await panel.locator('nav').getByRole('button', {name:'Files', exact:true}).click();
  await page.getByRole('button', {name:'Close workspace panel', exact:true}).click();
  await panel.waitFor({state:'detached'});
  await page.getByRole('button', {name:'Workspace', exact:true}).click();
  await panel.locator('.workbench-tree').waitFor();
  assert.equal(await panel.locator('.workbench-home').count(), 0);
  await page.getByRole('button', {name:'Close workspace panel', exact:true}).click();
  await page.screenshot({path:`/tmp/atomcode-chat-layout-${width}.png`});
  const composer = page.locator('.message-input');
  await composer.fill('Keep my draft');
  const rawPatch = Buffer.from('--- a/unicode file.txt\r\n+++ b/unicode file.txt\r\n@@ -1 +1 @@\r\n-旧\r\n+新\r\n');
  const upload = page.locator('input[type="file"][accept=".patch,.diff"]');
  await upload.setInputFiles({name:'中文 patch.patch', mimeType:'application/octet-stream', buffer:rawPatch});
  await page.waitForFunction(() => document.querySelector('.message-input')?.value.includes('artifact_id'));
  assert.deepEqual(patchUploads.at(-1).bytes, rawPatch);
  assert.equal(patchUploads.at(-1).session, id);
  const draft = await composer.inputValue();
  assert(draft.startsWith('Keep my draft'));
  assert(draft.includes(patchReference));
  assert(!draft.includes('--- a/unicode'), 'patch body must never enter composer/model text');
  const count = patchUploads.length;
  await upload.setInputFiles({name:'large.patch', mimeType:'application/octet-stream', buffer:Buffer.alloc(8*1024*1024+1, 65)});
  await page.getByRole('alert').filter({hasText:'Patch exceeds the 8 MiB import limit'}).waitFor();
  assert.equal(patchUploads.length, count);
  assert.equal(await composer.inputValue(), draft);
  patchReplyMode = 'fail';
  await upload.setInputFiles({name:'refused.patch', mimeType:'application/octet-stream', buffer:rawPatch});
  await page.getByRole('alert').filter({hasText:'Fixture import refused'}).waitFor();
  assert.equal(await composer.inputValue(), draft);
  patchReplyMode = 'ok';
  await upload.setInputFiles({name:'retry.patch', mimeType:'application/octet-stream', buffer:rawPatch});
  await page.waitForFunction(reference => document.querySelector('.message-input')?.value.split(reference).length === 3, patchReference);

  // A late reply must not insert a reference after leaving the live view.
  await composer.fill('Draft before leaving');
  patchReplyMode = 'hold';
  await upload.setInputFiles({name:'delayed.patch', mimeType:'application/octet-stream', buffer:rawPatch});
  for (let attempt = 0; attempt < 100 && !pendingPatchReplies.length; attempt++) await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(pendingPatchReplies.length, 1, 'delayed upload must reach server');
  emit({type:'state', running:true});
  if (width < 600) await page.locator('.mobile-menu-btn').click();
  await page.locator('.session-item-main').filter({hasText:'Other conversation'}).click();
  await page.getByText('Historical answer', {exact:true}).waitFor();
  for (const reply of pendingPatchReplies.splice(0)) reply();
  patchReplyMode = 'ok';
  await page.getByRole('button', {name:'Return to running session', exact:true}).click();
  await composer.waitFor();
  emit({type:'state', running:false});
  assert.equal(await composer.inputValue(), 'Draft before leaving');
  const userRow = page.locator('.user-message-wrapper').first();
  {
    await page.mouse.move(0,0);
    await page.waitForTimeout(150);
    assert.equal(await userRow.locator('.msg-actions').evaluate(el=>getComputedStyle(el).opacity), '0');
    await userRow.hover();
  }
  assert.match(await userRow.locator('.msg-time').textContent(), /^\d{2}:\d{2}$/);
  assert.match(await userRow.locator('.msg-time').getAttribute('title'), /^\d{4}-/);
  await userRow.getByRole('button',{name:'Edit message',exact:true}).click();
  assert.equal(await composer.inputValue(), specificationText.replace(/\r\n/g,'\n')+'\nDraft before leaving');
  assert.equal(specificationPinned,false,'editing only populates the draft');
  await composer.fill('Draft before leaving');
  await userRow.hover();
  await page.getByRole('button',{name:'Pin as task specification',exact:true}).click();
  const specifications=page.getByRole('dialog',{name:'Task specifications'});
  await specifications.waitFor();
  await specifications.evaluate(async el=>{await Promise.all(el.closest('.modal-overlay').getAnimations({subtree:true}).map(animation=>animation.finished));});
  const specBounds=await specifications.boundingBox();
  await page.screenshot({path:`/tmp/atomcode-spec-picker-${width}.png`});
  assert(specBounds.x>=0&&specBounds.x+specBounds.width<=width&&specBounds.y>=0&&specBounds.y+specBounds.height<=900,'specification picker fits viewport: '+JSON.stringify(specBounds));
  assert.equal(specificationPinned,false,'opening a source does not pin automatically');
  assert.equal(await specifications.locator('pre').textContent(),specificationText);
  await page.screenshot({path:`/tmp/atomcode-spec-review-${width}.png`});
  await specifications.getByRole('button',{name:'Pin as task specification',exact:true}).click();
  await specifications.getByRole('button',{name:'Unpin task specification',exact:true}).waitFor();
  assert.equal(specificationPinned,true);
  await specifications.getByRole('button',{name:'Close',exact:true}).click();
  await specifications.waitFor({state:'detached'});
  const inlineUnpin=page.getByRole('button',{name:'Unpin task specification',exact:true});
  assert.equal(await inlineUnpin.getAttribute('aria-pressed'),'true');
  await inlineUnpin.click();
  await page.getByRole('button',{name:'Pin as task specification',exact:true}).waitFor();
  assert.equal(specificationPinned,false);
  delete messages[0].source_seq;
  emit(snapshot());
  const fallbackPin=page.getByRole('button',{name:'Pin as task specification',exact:true});
  await page.waitForFunction(()=>document.querySelector('[title="Manage task specifications"]'));
  await page.locator('.user-message-wrapper').first().hover();
  await fallbackPin.click();
  await specifications.waitFor();
  await specifications.locator('.task-spec-list button').first().click();
  await specifications.locator('pre').waitFor();
  assert.equal(await specifications.locator('pre').textContent(),specificationText);
  assert.equal(specificationPinned,false,'missing event identity opens original-message review instead of guessing');
  await specifications.getByRole('button',{name:'Close',exact:true}).click();
  messages[0].source_seq=12;
  emit(snapshot());

  // Compressing between turns: another session is only browsed, so the compression is not cut short.
  const beforeCompression=switches;
  emit({type:'context_compacting', active:true});
  await page.locator('.conversation-activity').waitFor();
  if(width<600)await page.locator('.mobile-menu-btn').click();
  await page.locator('.session-item-main').filter({hasText:other.name}).click();
  await page.getByText('is summarizing its context',{exact:false}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Continue this session',exact:true}).count(),0);
  assert.equal(switches,beforeCompression);
  await page.getByRole('button',{name:'Return to running session',exact:true}).click();
  await page.locator('.conversation-activity').getByRole('timer').waitFor();
  // Nor is it cut short by a new chat or another directory: both wait, and nothing is created.
  const held=page.getByText('Start a new chat or switch directory once it finishes',{exact:false});
  if(width<600)await page.locator('.mobile-menu-btn').click();
  await page.locator('.sidebar-action').filter({hasText:'New chat'}).click();
  await held.waitFor();
  await page.locator('.conversation-activity').getByRole('timer').waitFor();
  assert.equal(creates,0);
  // The compact composer folds its directory button away until focused.
  if(width<600)await page.locator('.message-input').click();
  await page.locator('.input-cwd').click();
  await page.waitForTimeout(100);
  assert.equal(await page.locator('.cwd-picker').count(),0);
  emit({type:'context_compacting', active:false});
  await held.waitFor({state:'detached'});
  await page.locator('.conversation-activity').waitFor({state:'detached'});

  // Finishing opens the watched session for typing, but never under someone reading back.
  emit({type:'state', running:true});
  await page.locator('.session-running-mark').waitFor();
  if(width<600)await page.locator('.mobile-menu-btn').click();
  await page.locator('.session-item-main').filter({hasText:other.name}).click();
  await page.getByText('Historical answer',{exact:true}).waitFor();
  const beforeContinue=switches;
  const watched=page.locator('.session-chat-column .messages-container');
  await page.waitForTimeout(100);
  await watched.evaluate(el=>{el.scrollTop=Math.floor((el.scrollHeight-el.clientHeight)/2);});
  await page.waitForTimeout(50);
  // The daemon's own idle runtime holding it is not another terminal.
  holder={activity:'open',opens_in_place:true};
  emit({type:'state', running:false});
  await page.getByRole('button',{name:'Continue this session',exact:true}).waitFor();
  await page.waitForTimeout(1500);
  assert.equal(switches,beforeContinue,'reading back is not interrupted');
  // A turn that starts right after the last one ends (a queued message) is not the end.
  emit({type:'state', running:true});
  await page.getByText('The task is still running',{exact:false}).waitFor();
  await watched.evaluate(el=>{el.scrollTop=el.scrollHeight;});
  emit({type:'state', running:false});
  await page.waitForTimeout(300);
  emit({type:'state', running:true});
  await page.waitForTimeout(1500);
  assert.equal(switches,beforeContinue,'the gap between queued turns does not switch');
  // However long the gap: the runtime still holds a message for the bound session.
  emit({type:'queue_changed', items:[{client_input_id:'queued-1',text:'Queued next',images:0}]});
  emit({type:'state', running:false});
  await page.waitForTimeout(1500);
  assert.equal(switches,beforeContinue,'a queued message keeps the bound session in place');
  emit({type:'queue_changed', items:[]});
  await page.locator('.message-input').waitFor();
  assert.equal(await page.locator('.message-input').inputValue(),'Draft before leaving','the unsent draft survives');
  holder={activity:null,opens_in_place:false};
  await page.waitForFunction(() => !document.querySelector('.session-browse-notice'));
  assert.equal(switches,beforeContinue+1);
  assert.deepEqual(errors, []);
  await page.close();
 }
  {
    pagedBrowse=true; failOlder=true;
    const page=await browser.newPage({viewport:{width:1200,height:900}});
    await page.addInitScript(()=>{localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.sidebar.view.v1','flat');});
    // The composer can render before URL restoration opens the scoped stream.
    await Promise.all([
      page.waitForResponse(r => {
        const url = new URL(r.url());
        return url.pathname === '/live' && url.searchParams.get('session_id') === id && r.ok();
      }),
      page.goto(base+'/?sync=1&session=context-summary'),
    ]);
    await page.locator('.message-input').waitFor();
    emit({type:'state',running:true});
    await page.locator('.session-running-mark').waitFor();
    const before=switches;
    await page.locator('.session-item-main').filter({hasText:other.name}).click();
    await page.getByText('Historical answer',{exact:true}).waitFor();
    await page.locator('.turn-process-toggle').click();
    await page.locator('.tool-header').click();
    await page.getByText('Recent tool output',{exact:true}).waitFor();
    const prompt=page.getByText('Historical question',{exact:true});
    const top=(await prompt.boundingBox()).y;
    await page.locator('.history-load-more').evaluate(el=>el.click());
    await page.locator('.messages-container [role="alert"]').waitFor();
    assert.equal(await page.getByText('Historical answer',{exact:true}).count(),1,'older-page failure retains displayed history');
    await page.locator('.messages-container [role="alert"] button').evaluate(el=>el.click());
    await page.getByText('Older tool answer',{exact:true}).waitFor();
    assert.equal(await page.locator('.user-message-bubble').count(),3);
    assert.equal(await page.locator('.turn-nav-node').count(),3);
    await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    const afterTop=(await prompt.boundingBox()).y;
    assert(Math.abs(afterTop-top)<3,`prepending history preserves reading position: ${top} -> ${afterTop}`);
    assert.equal(await page.getByText('Recent tool output',{exact:true}).count(),1,'prepending preserves the expanded recent process and tool');
    await page.locator('.turn-process-toggle').first().click();
    await page.locator('.tool-header').first().click();
    await page.getByText('Older tool output',{exact:true}).waitFor();
    assert.equal(switches,before,'paging and expanding history never rebind the live runtime');
    await page.close(); pagedBrowse=false;
  }
  for (const refusal of [
    {ok:false,active_turn:true,error:'session switch rejected: ActiveTurn'},
    {ok:false,active_turn:false,error:'session switch rejected: RuntimeRejected("Failed { message: \"coding runtime is busy\" }")'},
    {ok:false,active_turn:true,error:'session switch rejected: ActiveTurn',idleReplay:true},
    {ok:false,active_turn:true,error:'session switch rejected: ActiveTurn',retry:true},
  ]) {
    const page=await browser.newPage({viewport:{width:1200,height:900}});
    await page.addInitScript(()=>{localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.sidebar.view.v1','flat');});
    await page.goto(base+'/?sync=1&session=context-summary');
    await page.locator('.message-input').waitFor();
    await page.getByText('The resource read boundary is ready.',{exact:false}).waitFor();
    switchRejection=refusal;
    await page.locator('.session-item-main').filter({hasText:other.name}).click();
    await page.locator('.session-switch-notice').filter({hasText:'Couldn’t switch sessions.'}).waitFor();
    assert.equal(await page.locator('.session-switch-notice').innerText().then(t=>t.includes('RuntimeRejected')),false);
    await page.waitForFunction(name=>document.querySelector('.session-item.active .session-item-name')?.textContent===name,meta.name);
    assert.equal(await page.locator('.session-item.active .session-item-name').innerText(),meta.name);
    await page.locator('.message-input').waitFor();
    if (refusal.retry) {
      switchRejection=null;
      await page.getByRole('button',{name:'Retry switch',exact:true}).click();
      await page.getByText('Historical answer',{exact:true}).waitFor();
      await page.waitForFunction(() => !document.querySelector('.session-switch-notice'));
      await page.close();
      continue;
    }
    if (refusal.idleReplay) {
      // No locally observed turn/terminal: an idle replay still clears Busy.
      emit({type:'state',running:false});
    } else if (refusal.active_turn) {
      emit({type:"state",running:true});
      await page.waitForTimeout(100);
      emit({type:"state",running:false,stop_reason:"end_turn"});
    } else {
      // A successful authoritative handover also invalidates a previous refusal.
      emit({type:"session_switched",session_id:id});
    }
    await page.waitForFunction(() => !document.querySelector(".session-switch-notice"));
    switchRejection=null;
    const count=switches;
    await page.locator('.session-item-main').filter({hasText:other.name}).click();
    await page.getByText('Historical answer',{exact:true}).waitFor();
    assert.equal(switches,count+1,'busy rejection must keep sync available for a later retry');
    await page.waitForFunction(() => !document.querySelector('.session-switch-notice'));
    await page.close();
  }
  console.log('session browsing: history while running, return, held elsewhere, auto-continue: passed');
} finally {
  await browser.close();
  for (const client of clients) client.end();
  await new Promise(resolve => server.close(resolve));
}
