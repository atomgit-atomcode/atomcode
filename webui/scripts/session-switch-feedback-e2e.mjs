// Real app with synthetic HTTP/SSE; no user session or provider calls.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const original = {id:'switch-original', name:'Original session', working_dir:'/fixture', project_hash:'fixture', created_at:1700000000, updated_at:1700000001, message_count:2};
const target = {...original, id:'switch-occupied', name:'Occupied session'};
const copy = {...target, id:'switch-copy', name:'Copied session'};
const created = {...original, id:'switch-created', name:'New session', message_count:0};
const slow = ms => new Promise(resolve=>setTimeout(resolve,ms));
const metadata = id => [original,target,copy,created].find(row => row.id === id) ?? original;
const short = [{role:'user',content:'Persisted question'}, {role:'assistant',content:'Persisted answer'}];
const long = [...Array.from({length:30},(_,i) => [{role:'user',content:`Question ${i}`},{role:'assistant',content:'A line of the reply.\n\n'.repeat(6)}]).flat(), ...short];
let messages = short;
let mode = 'reject';
let current = original.id;
let switches = 0;
let early = () => {};
const clients=new Set();
const server = createServer(async (req,res) => {
  const url = new URL(req.url,'http://localhost');
  const path = url.pathname;
  const json = value => {res.setHeader('Content-Type','application/json');res.end(JSON.stringify(value));};
  if(path === '/live/switch_session') {
    let body='';for await(const chunk of req) body+=chunk;
    const {session_id:id} = JSON.parse(body);switches++;
    if(mode === 'new' && id === created.id) {await slow(250);current=id;return json({ok:true,session_id:id});}
    if(mode === 'slow') await slow(700);
    if(mode === 'cold') return json({ok:false,active_turn:false,error:'session switch rejected: Unbound'});
    if(id === target.id) {
      if(mode === 'busy') return json({ok:false,active_turn:true,error:'session switch rejected: ActiveTurn'});
      if(mode === 'busy-late') {
        current=target.id;
        for(const client of clients) client.write(`data: ${JSON.stringify({type:'session_switched',session_id:target.id})}\n\n`);
        await new Promise(resolve=>setTimeout(resolve,350));
        return json({ok:false,active_turn:true,error:'session switch rejected: ActiveTurn'});
      }
      if(mode === 'reject') return json({ok:false,active_turn:false,error:'session is already in use by another runtime'});
      if(mode === 'http') {res.statusCode=409;return json({error:'Fixture session lease refused',code:'session_in_use'});}
      current=copy.id;return json({ok:true,session_id:copy.id,forked_from:target.id});
    }
    current=id;return json({ok:true,session_id:id});
  }
  if(path === '/live') {
    if(mode === 'cold' || mode === 'early') current=url.searchParams.get('session_id') ?? current;
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store'});
    if(mode === 'early') {res.flushHeaders();await new Promise(resolve=>{early=resolve;setTimeout(resolve,8000);});}
    res.write(`data: ${JSON.stringify({type:'snapshot',session_id:current,session_name:metadata(current).name,project_hash:'fixture',working_dir:'/fixture',provider:'fixture',model:'fixture',mode:'build',messages:current === created.id ? [] : messages})}\n\n`);
    res.write('data: {"type":"state","running":false}\n\n');clients.add(res);req.on('close',()=>clients.delete(res));return;
  }
  if(path === '/live/message') {
    let body='';for await(const chunk of req) body+=chunk;
    const {message,client_input_id}=JSON.parse(body);
    // The stream's first snapshot, taken before this message, arrives after it.
    early();await new Promise(resolve=>setTimeout(resolve,300));
    for(const client of clients) client.write(`data: ${JSON.stringify({type:'user',session_id:current,text:message,images:[],client_input_id,turn_id:1})}\n\ndata: ${JSON.stringify({type:'text',session_id:current,content:'Early reply'})}\n\n`);
    return json({accepted:true,disposition:'started',generation:1,turn_id:1,provider:'fixture',provider_change_applied:true});
  }
  if(path === '/sessions' && req.method === 'POST') {await slow(100);return json(created);}
  if(path === '/project') return json({working_dir:'/fixture',project_hash:'fixture'});
  if(path === '/config') return json({providers:[],notifications:{enabled:false}});
  if(path === '/models') return json([{name:'fixture',model:'fixture',provider:'fixture',effort_levels:[]}]);
  if(path.startsWith('/sessions/resolve/')) return json(metadata(path.split('/').pop()));
  if(path.endsWith('/transcript')) return json({session_id:current,turns:[]});
  if(path.startsWith('/projects/fixture/sessions/')) return json({...metadata(path.split('/').pop()),messages:path.endsWith(created.id) ? [] : messages});
  if(path === '/live/mode') return json({mode:'build'});
  if(path === '/live/session') return json({success:true,session_id:current});
  if(path === '/sessions' || path === '/projects/fixture/sessions') return json([original,target]);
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
  for(const width of [1200,390]) for(const scenario of ['reject','fork','http','busy','busy-late']) {
    mode=scenario;current=original.id;
    const page=await browser.newPage({viewport:{width,height:900}});
    await page.addInitScript(() => {localStorage.setItem('atomcode.sidebar.view.v1','flat');localStorage.setItem('atomcode.lang','en');});
    await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=switch-original`);
    await page.getByText('Persisted answer',{exact:true}).waitFor({timeout:10000}).catch(async error => {console.log(await page.locator('body').innerText());throw error;});
    const before=switches;
    if(width<600) await page.locator('.mobile-menu-btn').click();
    await page.locator('.session-item-main').filter({hasText:'Occupied session'}).click();
    const notice=page.locator('.session-switch-notice');
    if(scenario === 'busy-late') {
      await page.waitForTimeout(900);
      assert.equal(current,target.id);
      assert.equal(await page.locator('.session-item.active .session-item-name').innerText(),target.name);
      assert.equal(await notice.count(),0,'late Busy must not undo an acknowledged switch');
      await page.close();continue;
    }
    await notice.waitFor();
    if(scenario === 'busy') {
      const retry=notice.getByRole('button',{name:'Retry switch',exact:true});
      const dismiss=notice.getByRole('button',{name:'Dismiss',exact:true});
      await retry.waitFor();
      await notice.getByText('Couldn’t switch sessions. You’re still in “Original session”.',{exact:true}).waitFor({timeout:10000});
      const column=await page.locator('.session-chat-column').boundingBox();
      const banner=await notice.boundingBox();
      const action=await retry.boundingBox(), close=await dismiss.boundingBox();
      assert(Math.abs(banner.x+banner.width/2-column.x-column.width/2)<1,'notice centered in the chat column');
      assert(banner.y>=column.y && banner.y-column.y<16,'notice at the top');
      assert(action.x+action.width<close.x && close.width>=32,'separate action targets');
      assert(close.x+close.width<=column.x+column.width,'dismiss stays inside chat');
      await dismiss.click();
      await notice.waitFor({state:'detached'});
      assert.equal(current,original.id);
      await page.close();continue;
    }
    if(scenario === 'fork') {
      await page.waitForFunction(() => document.querySelector('.session-switch-notice')?.textContent.includes('forked'));
      await page.getByText('Persisted answer',{exact:true}).waitFor();
      assert.match(await notice.innerText(),/forked/);
    } else if(scenario === 'reject') {
      await page.waitForFunction(() => document.querySelector('.session-switch-notice')?.textContent.includes('another atomcode'));
      await page.getByText('Persisted answer',{exact:true}).waitFor();
      assert.match(await notice.innerText(),/another atomcode/);
    } else {
      await page.waitForFunction(() => document.querySelector('.session-switch-notice')?.textContent.includes('Fixture session lease refused'));
    }
    assert(switches>before);
    await page.evaluate(() => Promise.all(document.getAnimations()
      .filter(animation => animation.effect?.getTiming().iterations !== Infinity)
      .map(animation => animation.finished.catch(() => {}))));
    await page.screenshot({path:`/tmp/atomcode-session-switch-${scenario}-${width}.png`});
    await notice.getByRole('button').click();
    await notice.waitFor({state:'detached'});
    await page.close();
  }
  // Opened straight on a session. With nothing running yet the stream itself
  // starts it and sync stays on; refused for another reason, the page works on
  // its own. Either way the history shows and a message can be written and sent.
  for(const scenario of ['cold','http']) {
    mode=scenario;current=original.id;
    const page=await browser.newPage({viewport:{width:1200,height:900}});
    await page.addInitScript(() => localStorage.setItem('atomcode.lang','en'));
    await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=switch-occupied`);
    await page.getByText('Persisted answer',{exact:true}).waitFor({timeout:10000});
    await page.locator('.message-input').fill('Still here');
    await page.waitForFunction(() => {const send=document.querySelector('.btn-send');return send && !send.disabled && !document.querySelector('.connection-status');},null,{timeout:10000});
    assert.equal(await page.locator('.session-switch-notice').count(),scenario === 'cold' ? 0 : 1);
    if(scenario === 'http') assert.equal(await page.locator('.session-switch-notice').innerText().then(text=>/Error:/.test(text)),false);
    assert.equal(new URL(page.url()).searchParams.get('sync'),scenario === 'cold' ? '1' : null);
    assert.equal(current,scenario === 'cold' ? target.id : original.id);
    await page.close();
  }
  // Typing starts at once in a new conversation, while it is still being made:
  // the page neither flashes the other layout nor takes the caret away.
  {
    mode='new';current=original.id;
    const page=await browser.newPage({viewport:{width:1200,height:900}});
    await page.addInitScript(() => localStorage.setItem('atomcode.lang','en'));
    await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=switch-original`);
    await page.getByText('Persisted answer',{exact:true}).waitFor({timeout:10000});
    await page.getByRole('button',{name:'New chat'}).first().click();
    await page.locator('.landing-suggestion').first().waitFor();
    await page.evaluate(() => {window.flashes=0;new MutationObserver(() => {if(!document.querySelector('.landing-suggestion')) window.flashes++;}).observe(document.body,{childList:true,subtree:true});});
    await page.locator('.message-input').click();
    const typed='typed while the conversation is being created';
    await page.keyboard.type(typed,{delay:20});
    assert.equal(current,created.id);
    assert.equal(await page.locator('.message-input').inputValue(),typed);
    assert.equal(await page.evaluate(() => window.flashes),0);
    await page.close();
  }
  // Sent before the stream delivered its first snapshot: the message and its
  // reply still show, once.
  {
    mode='early';current=original.id;
    const page=await browser.newPage({viewport:{width:1200,height:900}});
    await page.addInitScript(() => localStorage.setItem('atomcode.lang','en'));
    await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=switch-original`);
    await page.locator('.message-input').fill('Sent early');
    await page.waitForFunction(() => {const send=document.querySelector('.btn-send');return send && !send.disabled;},null,{timeout:6000});
    await page.locator('.message-input').press('Enter');
    await page.getByText('Early reply',{exact:true}).waitFor({timeout:6000});
    assert.equal(await page.locator('.messages-container').getByText('Sent early',{exact:true}).count(),1);
    await page.close();
  }
  // Left at its very top, a conversation passes neither its place nor its arrow
  // on: nothing to jump to while the next one loads, and that one opens at its
  // latest message. So does the first when it is opened again. The loading page
  // says enough; only a switch that fails is reported.
  for(const sync of ['&sync=1','']) {
    mode='slow';current=original.id;messages=long;
    const page=await browser.newPage({viewport:{width:1200,height:900}});
    await page.addInitScript(() => {localStorage.setItem('atomcode.sidebar.view.v1','flat');localStorage.setItem('atomcode.lang','en');});
    await page.route('**/projects/fixture/sessions/*', async route => {await slow(700);await route.continue();});
    await page.goto(`http://127.0.0.1:${server.address().port}/?session=switch-original${sync}`);
    const fromEnd=() => page.locator('.messages-container').evaluate(el => Math.round(el.scrollHeight-el.scrollTop-el.clientHeight));
    const arrow=page.locator('.jump-to-bottom');
    for(const name of [target.name,original.name]) {
      await page.getByText('Persisted answer',{exact:true}).waitFor({timeout:10000});
      await page.locator('.messages-container').hover();
      await page.mouse.wheel(0,-99999);
      await arrow.waitFor();
      await page.locator('.session-item-main').filter({hasText:name}).click();
      if(name === target.name) {
        await page.locator('.skeleton-conversation').waitFor();
        assert.equal(await arrow.count(),0,'no arrow over the loading page');
        assert.equal(await page.locator('.session-switch-notice').count(),0,'a switch that works needs no notice');
        await page.locator('.skeleton-conversation').waitFor({state:'detached'});
      }
      await page.waitForTimeout(1000);
      assert.equal(await arrow.count(),0,`${name} opens without the arrow`);
      assert(await fromEnd() <= 2,`${name} opens at its latest message`);
    }
    await page.close();
  }
  messages=short;
  console.log('Session rejection rollback, fork history and structured HTTP errors remain visible');
} finally {await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
