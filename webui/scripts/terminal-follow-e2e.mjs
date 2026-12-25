// Sync on: the terminal goes where the page goes. A second window on the
// terminal's session is never dragged along, and neither is the terminal then
// (#1905). Real app with synthetic HTTP/SSE that moves a runtime the way the
// daemon does; no user session or provider calls.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const rows = ['Alpha','Bravo','Charlie'].map((name,i) => ({id:`s-${name.toLowerCase()}`,name:`${name} session`,working_dir:'/fixture',project_hash:'fixture',created_at:1700000000,updated_at:1700000001+i,message_count:2}));
const [alpha,bravo,charlie] = rows;
const history = id => [{role:'user',content:'Question'},{role:'assistant',content:`History of ${id}`}];
let terminal = alpha.id;
const running = new Set();
const questions = new Map(); // session id → its unanswered request, which its runtime keeps
const asked = [];
const messaged = [];
let acceptMessage = null; // held until called
const clients = new Set(); // {res, id}
const send = (client,event) => client.res.write(`data: ${JSON.stringify(event)}\n\n`);
const server = createServer(async (req,res) => {
  const url = new URL(req.url,'http://localhost'), path = url.pathname;
  const json = value => {res.setHeader('Content-Type','application/json');res.end(JSON.stringify(value));};
  const body = async () => {let text='';for await(const chunk of req) text+=chunk;return JSON.parse(text);};
  if(path === '/live/switch_session') {
    const {session_id:id,follow} = await body();
    asked.push([id,follow ?? null]);
    const from = terminal;
    if(!follow || id === from || questions.has(from)) return json({ok:true,session_id:id,forked_from:null,moved_from:null});
    terminal = id;
    for(const client of clients) if(client.id === from) {client.id=id;send(client,{type:'session_switched',session_id:id});send(client,{type:'state',running:false});}
    // The stream often announces the move before the request is answered.
    await new Promise(resolve => setTimeout(resolve,300));
    return json({ok:true,session_id:id,forked_from:null,moved_from:from});
  }
  if(path === '/sessions' && req.method === 'POST') {
    await body();
    const name=rows.length === 3 ? 'Delta' : 'Echo';
    const made={...alpha,id:`s-${name.toLowerCase()}`,name:`${name} session`,message_count:0};rows.push(made);
    return json(made);
  }
  if(path === '/live/message') {
    const {session_id:id} = await body();
    messaged.push(id);
    await new Promise(resolve => {acceptMessage=resolve;});
    return json({accepted:true,generation:1,turn_id:1,disposition:'started',session_id:id});
  }
  if(path === '/live') {
    const wanted = url.searchParams.get('session_id');
    const id = rows.some(row => row.id === wanted) ? wanted : terminal;
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store'});
    const client={res,id};clients.add(client);req.on('close',()=>clients.delete(client));
    send(client,{type:'snapshot',session_id:id,session_name:id,project_hash:'fixture',working_dir:'/fixture',provider:'fixture',model:'fixture',mode:'build',messages:history(id),terminal:id===terminal?'here':'beside'});
    send(client,{type:'state',running:running.has(id)});
    if(questions.has(id)) send(client,questions.get(id));
    return;
  }
  const row = id => rows.find(item => item.id === id) ?? alpha;
  if(path === '/project') return json({working_dir:'/fixture',project_hash:'fixture'});
  if(path === '/config') return json({providers:[],notifications:{enabled:false}});
  if(path === '/models') return json([{name:'fixture',model:'fixture',provider:'fixture',effort_levels:[]}]);
  if(path.startsWith('/sessions/resolve/')) return json(row(path.split('/').pop()));
  if(path.endsWith('/transcript')) return json({session_id:alpha.id,turns:[]});
  if(path.endsWith('/activity')) return json({activity:null,opens_in_place:false,in_terminal:false});
  if(path.startsWith('/projects/fixture/sessions/')) {const id=path.split('/').pop();return json({...row(id),messages:history(id)});}
  if(path === '/live/mode') return json({mode:'build'});
  if(path === '/sessions' || path === '/projects/fixture/sessions') return json(rows.map(row => questions.has(row.id) ? {...row,activity:'waiting',opens_in_place:true,in_terminal:row.id === terminal} : row));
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
  const context=await browser.newContext({viewport:{width:1200,height:900}});
  await context.addInitScript(() => {localStorage.setItem('atomcode.sidebar.view.v1','flat');localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
  const open = async () => {const page=await context.newPage();await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1`);await shows(page,terminal);return page;};
  const shows = (page,id) => page.getByText(`History of ${id}`,{exact:true}).waitFor({timeout:10000});
  const pick = (page,session) => page.locator('.session-item-main').filter({hasText:session.name}).click();
  const synced = (page,on) => page.locator(`.btn-sync[aria-pressed="${on}"]`).waitFor({timeout:10000});

  const one=await open();
  await synced(one,true);
  // A renderer crash skips pagehide. Wait until the two tabs are actually
  // watching each other, then verify the survivor can navigate on its own.
  if (browser.browserType().name() === 'chromium') {
    const peer = await open();
    await synced(peer,true);
    const watching = count => one.waitForFunction(async expected => {
      const {pending} = await navigator.locks.query();
      return pending.filter(lock => lock.name.startsWith('atomcode-terminal-follow:')).length === expected;
    }, count, {timeout:10000});
    await watching(2);
    const client = await context.newCDPSession(peer);
    const crashed = peer.waitForEvent('crash', {timeout:10000});
    void client.send('Page.crash').catch(() => {});
    await crashed;
    await watching(0);
    await peer.close();
  }
  await pick(one,bravo);await shows(one,bravo.id);
  assert.deepEqual(asked.splice(0),[[bravo.id,'when_free']]);
  assert.equal(terminal,bravo.id,'one window: the terminal follows');
  await synced(one,true);
  // Announced first, answered later: still a switch that went through.
  await one.locator('.message-input').fill('hello');
  await one.locator('.btn-send').waitFor({timeout:5000});

  const two=await open();
  await synced(two,true);
  await pick(two,charlie);await shows(two,charlie.id);
  await synced(two,false);
  assert.deepEqual(asked.splice(0),[[charlie.id,null]],'two windows: it goes on alone');
  assert.equal(terminal,bravo.id);
  await one.waitForTimeout(300);
  await shows(one,bravo.id);await synced(one,true);

  // The button brings the terminal to the independent window's session.
  await one.close();
  await two.locator('.btn-sync').click();
  await synced(two,true);
  assert.deepEqual(asked.splice(0),[[charlie.id,'now']]);
  assert.equal(terminal,charlie.id);
  await shows(two,charlie.id);

  // While a task runs another session still opens ready to type in: the task
  // keeps its runtime, and is there to come back to.
  running.add(charlie.id);
  for(const client of clients) if(client.id === charlie.id) send(client,{type:'state',running:true});
  await two.locator('.btn-stop').first().waitFor({timeout:10000});
  await pick(two,alpha);
  await shows(two,alpha.id);
  await two.locator('.message-input').waitFor({timeout:10000});
  assert.equal(await two.locator('.session-browse-card').count(),0);
  assert.deepEqual(asked.splice(0),[[alpha.id,'when_free']]);
  assert.equal(terminal,alpha.id);
  // History and the stop button can appear before the replacement SSE stream.
  // Sending approval to the old stream loses it when the page reconnects.
  await Promise.all([
    two.waitForResponse(response => {
      const url = new URL(response.url());
      return url.pathname === '/live' && url.searchParams.get('session_id') === charlie.id;
    }, {timeout:10000}),
    pick(two,charlie),
  ]);
  await shows(two,charlie.id);
  await two.locator('.btn-stop').first().waitFor({timeout:10000});
  assert.deepEqual(asked.splice(0),[[charlie.id,'when_free']]);

  // A question keeps the terminal where it is, not the page: that goes on alone,
  // and finds the question again when it comes back.
  const ask = event => {for(const client of clients) if(client.id === terminal) send(client,event);};
  const question={type:'permission_request',tool_name:'bash',reason:'May I',call_id:'c1',approval_id:'a1',arguments:'{"command":"pwd"}'};
  questions.set(charlie.id,question);ask(question);
  const mayI = () => two.getByText('May I',{exact:true});
  await mayI().waitFor({timeout:10000});
  await pick(two,bravo);await shows(two,bravo.id);
  await two.locator('.message-input').waitFor({timeout:10000});
  assert.equal(await two.locator('.session-browse-card').count(),0);
  await mayI().waitFor({state:'detached',timeout:10000});
  await synced(two,false);
  assert.deepEqual(asked.splice(0),[[bravo.id,'when_free']]);
  assert.equal(terminal,charlie.id,'the terminal stays with its question');
  // The first stream after reload must already be scoped. Otherwise an
  // unscoped snapshot of Charlie can arrive late and overwrite Bravo.
  const [restored] = await Promise.all([
    two.waitForRequest(req => new URL(req.url()).pathname === '/live', {timeout:10000}),
    two.reload(),
  ]);
  assert.equal(new URL(restored.url()).searchParams.get('session_id'),bravo.id);
  await shows(two,bravo.id); // the list now says it waits
  await two.getByText('Waiting',{exact:false}).first().waitFor({timeout:10000});
  await pick(two,charlie);await shows(two,charlie.id);
  await mayI().waitFor({timeout:10000});
  assert.equal(await two.locator('.session-browse-card').count(),0);
  asked.length=0;
  // A new conversation can be started meanwhile, too.
  await two.getByText('New chat',{exact:true}).first().click();
  await shows(two,'s-delta');
  await two.locator('.message-input').waitFor({timeout:10000});
  assert.equal(terminal,charlie.id);
  await pick(two,charlie);await shows(two,charlie.id);
  await mayI().waitFor({timeout:10000});
  questions.clear();
  ask({type:'tool_result',id:'c1',name:'bash',output:'/fixture',success:true});
  await mayI().waitFor({state:'detached',timeout:10000});
  await synced(two,true);
  asked.length=0;
  await pick(two,bravo);
  await two.locator('.message-input').waitFor({timeout:10000});

  // It does not leave a message the runtime has not taken up yet.
  await shows(two,bravo.id);
  assert.deepEqual(asked.splice(0),[[bravo.id,'when_free']]);
  assert.equal(terminal,bravo.id,'answered: the terminal follows again');
  await two.locator('.message-input').fill('on its way');
  await two.locator('.btn-send').click();
  await two.locator('.btn-stop').first().waitFor({timeout:10000});
  await pick(two,alpha);
  await two.locator('.session-browse-card').waitFor({timeout:10000});
  assert.equal(await two.getByRole('button',{name:'Continue this session',exact:true}).count(),0);
  acceptMessage();
  await two.getByRole('button',{name:'Continue this session',exact:true}).click();
  await two.locator('.message-input').waitFor({timeout:10000});
  assert.equal(await two.locator('.message-input').inputValue(),'','not handed back as a draft');
  assert.deepEqual(asked.splice(0),[[alpha.id,'when_free']]);

  // A task runs in one window: a second one talks to another session, or a new
  // one, right away. Neither the terminal nor the first window moves.
  running.delete(bravo.id);running.add(alpha.id);messaged.length=0;
  ask({type:'state',running:true});
  await two.locator('.btn-stop').first().waitFor({timeout:10000});
  const three=await open();
  await three.locator('.btn-stop').first().waitFor({timeout:10000});
  const say = async (text,count) => {
    await three.locator('.message-input').fill(text);
    await three.locator('.btn-send').click();
    for(let i=0;i<100 && messaged.length<count;i++) await three.waitForTimeout(50);
    acceptMessage();
  };
  await pick(three,bravo);await shows(three,bravo.id);
  await synced(three,false);
  await say('in parallel',1);
  await three.locator('.btn-stop').first().waitFor({timeout:10000});
  await three.getByText('New chat',{exact:true}).first().click();
  await shows(three,'s-echo');
  await say('in a new one',2);
  assert.deepEqual(messaged,[bravo.id,'s-echo']);
  assert.deepEqual(asked.splice(0),[[bravo.id,null],['s-echo',null]]);
  assert.equal(terminal,alpha.id);
  await shows(two,alpha.id);await synced(two,true);
  await two.locator('.btn-stop').first().waitFor({timeout:10000});
  console.log('The terminal follows the page that leads it, and only that one');
} finally {await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
