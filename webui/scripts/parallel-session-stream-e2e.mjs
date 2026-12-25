// Opening a conversation beside the terminal's moves no runtime, so nothing is
// announced on the stream left behind: the page must follow by itself (#1905).
// Real app with synthetic HTTP/SSE; no user session or provider calls.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const terminal = {id:'parallel-terminal', name:'Terminal session', working_dir:'/fixture', project_hash:'fixture', created_at:1700000000, updated_at:1700000001, message_count:2};
const beside = {...terminal, id:'parallel-beside', name:'Beside session'};
const metadata = id => [terminal,beside].find(row => row.id === id) ?? terminal;
const history = id => [{role:'user',content:'Question'}, {role:'assistant',content:`History of ${id}`}];
// Each session has its own stream, as each has its own runtime.
const streams = new Map([[terminal.id,new Set()],[beside.id,new Set()]]);
let opened = [];
const emit = (id, event) => {for(const client of streams.get(id)) client.write(`data: ${JSON.stringify(event)}\n\n`);};
const server = createServer(async (req,res) => {
  const url = new URL(req.url,'http://localhost');
  const path = url.pathname.replace(/^\/(api|webui)\//, '/');
  const json = value => {res.setHeader('Content-Type','application/json');res.end(JSON.stringify(value));};
  const body = async () => {let text='';for await(const chunk of req) text+=chunk;return JSON.parse(text);};
  if(path === '/live/switch_session') return json({ok:true,session_id:(await body()).session_id,forked_from:null,moved_from:null});
  if(path === '/live/message') {
    const {session_id:id,message,client_input_id} = await body();
    json({accepted:true,disposition:'started',generation:1,turn_id:1,provider:'fixture',provider_change_applied:true});
    emit(id,{type:'user',text:message,images:[],client_input_id});
    emit(id,{type:'state',running:true});
    emit(id,{type:'text',content:`Reply in ${id}`});
    emit(id,{type:'state',running:false});
    return;
  }
  if(path === '/live') {
    const asked = url.searchParams.get('session_id');
    const id = streams.has(asked) ? asked : terminal.id;
    opened.push(id);
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store'});
    res.write(`data: ${JSON.stringify({type:'snapshot',session_id:id,session_name:metadata(id).name,project_hash:'fixture',working_dir:'/fixture',provider:'fixture',model:'fixture',mode:'build',messages:history(id)})}\n\n`);
    res.write('data: {"type":"state","running":false}\n\n');
    streams.get(id).add(res);req.on('close',()=>streams.get(id).delete(res));return;
  }
  if(path === '/project') return json({working_dir:'/fixture',project_hash:'fixture'});
  if(path === '/config') return json({providers:[],notifications:{enabled:false}});
  if(path === '/models') return json([{name:'fixture',model:'fixture',provider:'fixture',effort_levels:[]}]);
  if(path.startsWith('/sessions/resolve/')) return json(metadata(path.split('/').pop()));
  if(path.endsWith('/transcript')) return json({session_id:terminal.id,turns:[]});
  if(path.startsWith('/projects/fixture/sessions/')) {const id=path.split('/').pop();return json({...metadata(id),messages:history(id)});}
  if(path === '/live/mode') return json({mode:'build'});
  if(path === '/sessions' || path === '/projects/fixture/sessions') return json([terminal,beside]);
  if(path === '/projects' || path === '/skills' || path === '/chat/active') return json([]);
  try {
    const file=resolve(root,path === '/' ? 'index.html' : '.'+path);
    if(!file.split('\\').join('/').startsWith(root.split('\\').join('/') + '/')) throw new Error('path');
    res.setHeader('Content-Type',({'.html':'text/html','.js':'text/javascript','.css':'text/css'})[extname(file)] ?? 'application/octet-stream');
    res.end(await readFile(file));
  }catch{res.writeHead(404);res.end();}
});
await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
const browser=await e2eLaunch({executablePath:process.env.CONTEXT_BROWSER ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
try {
  const page=await browser.newPage({viewport:{width:1200,height:900}});
  await page.addInitScript(() => {localStorage.setItem('atomcode.sidebar.view.v1','flat');localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
  await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=parallel-terminal`);
  await page.getByText(`History of ${terminal.id}`,{exact:true}).waitFor({timeout:10000});
  // There, and back to the terminal's own session: neither is announced.
  for(const session of [beside,terminal]) {
    opened=[];
    await page.locator('.session-item-main').filter({hasText:session.name}).click();
    await page.getByText(`History of ${session.id}`,{exact:true}).waitFor({timeout:10000});
    await page.waitForTimeout(500);
    await page.locator('.message-input').fill('hello');
    await page.locator('.btn-send').click();
    await page.getByText(`Reply in ${session.id}`,{exact:true}).waitFor({timeout:5000});
    assert.deepEqual(opened,[session.id],'one new stream, on the session now shown');
  }
  await page.close();

  // A lost switch reply and a prolonged gateway outage must never silently
  // detach the terminal or send the draft down the standalone /chat route.
  const remote = await browser.newPage({viewport:{width:1200,height:900}});
  remote.setDefaultTimeout(10000);
  await remote.addInitScript(() => {localStorage.setItem('atomcode.sidebar.view.v1','flat');localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
  const sent = [];
  remote.on('request', req => {
    if (['/api/chat','/api/live/message'].includes(new URL(req.url()).pathname)) sent.push(new URL(req.url()).pathname);
  });
  await remote.goto(`http://127.0.0.1:${server.address().port}/webui/?sync=1&session=parallel-terminal#relay=fixture-route-0001&token=fixture-token-0001`);
  await remote.getByText(`History of ${terminal.id}`,{exact:true}).waitFor();
  let switches = 0, failures = 0, restored = false;
  await remote.route('**/api/live/switch_session', route => {
    switches++;
    return route.fulfill({status:502, body:'Bad gateway'});
  });
  await remote.route('**/api/live?*', route => {
    if (restored) return route.continue();
    failures++;
    return failures===1 ? route.fulfill({status:502, body:'Bad gateway'})
      : route.fulfill({status:404, json:{error:'session unavailable'}});

  });
  await remote.locator('.session-item-main').filter({hasText:beside.name}).click();
  await remote.waitForFunction(() => document.querySelector('.btn-send')?.disabled);
  assert.equal(await remote.locator('.connection-status').count(),0);
  const initialHeight = await remote.locator('.input-box').evaluate(el=>el.offsetHeight);
  const input = remote.locator('.message-input');
  await input.fill('keep me');
  await input.press('Enter');
  await remote.locator('.connection-status').waitFor();
  assert.equal(await remote.locator('.input-box').evaluate(el=>el.offsetHeight),initialHeight);
  assert.equal(await remote.locator('.input-attach-error').count(),0);
  // A browser online event should interrupt a pending backoff immediately.
  for(let i=0; i<80 && failures < 8; i++) {
    await remote.evaluate(() => window.dispatchEvent(new Event('online')));
    await remote.waitForTimeout(100);
  }
  assert(failures >= 8);
  assert.equal(new URL(remote.url()).searchParams.get('sync'),'1');
  const retry = remote.getByRole('button',{name:'Session unavailable · Retry'});
  await retry.waitFor({timeout:12000});
  assert.equal(await remote.locator('.input-box').evaluate(el=>el.offsetHeight),initialHeight);
  restored = true;
  await retry.click();
  await remote.getByText(`History of ${beside.id}`,{exact:true}).waitFor();
  await remote.locator('.connection-status').waitFor({state:'hidden'});
  assert.equal(await input.inputValue(),'keep me');
  assert.deepEqual(sent,[]);
  assert.equal(switches,1);
  await remote.locator('.btn-send').click();
  await remote.getByText(`Reply in ${beside.id}`,{exact:true}).waitFor();
  assert.deepEqual(sent,['/api/live/message']);
  console.log('PASS: relay session switch, repeated 404s after 502, online recovery and manual send');

  // Explicitly detach before a late switch response arrives.
  await remote.unroute('**/api/live/switch_session');
  let release;
  const held = new Promise(resolve => { release = resolve; });
  await remote.route('**/api/live/switch_session', async route => {
    await held;
    await route.fulfill({status:502,body:'Bad gateway'});
  });
  const switching = remote.waitForRequest('**/api/live/switch_session');
  await remote.locator('.session-item-main').filter({hasText:terminal.name}).click();
  await switching;
  await remote.locator('.btn-sync.active').click();
  await remote.waitForFunction(() => !new URL(location.href).searchParams.has('sync'));
  opened = [];
  const finished = remote.waitForResponse('**/api/live/switch_session');
  release();
  await finished;
  await remote.getByText(`History of ${terminal.id}`,{exact:true}).waitFor();
  await remote.waitForTimeout(500);
  assert.deepEqual(opened,[]);
  assert.equal(await remote.locator('.btn-sync').getAttribute('aria-pressed'),'false');
  assert.equal(await remote.locator('.connection-status').count(),0);
  console.log('PASS: late switch failure does not undo explicit detach');
  console.log('A conversation opened beside the terminal shows its replies without a refresh');
} finally {await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
