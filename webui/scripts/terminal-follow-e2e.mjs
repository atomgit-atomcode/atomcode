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
const asked = [];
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
    if(!follow || id === from) return json({ok:true,session_id:id,forked_from:null,moved_from:null});
    terminal = id;
    for(const client of clients) if(client.id === from) {client.id=id;send(client,{type:'session_switched',session_id:id});send(client,{type:'state',running:false});}
    // The stream often announces the move before the request is answered.
    await new Promise(resolve => setTimeout(resolve,300));
    return json({ok:true,session_id:id,forked_from:null,moved_from:from});
  }
  if(path === '/live') {
    const wanted = url.searchParams.get('session_id');
    const id = rows.some(row => row.id === wanted) ? wanted : terminal;
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store'});
    const client={res,id};clients.add(client);req.on('close',()=>clients.delete(client));
    send(client,{type:'snapshot',session_id:id,session_name:id,project_hash:'fixture',working_dir:'/fixture',provider:'fixture',model:'fixture',mode:'build',messages:history(id),terminal:id===terminal?'here':'beside'});
    send(client,{type:'state',running:running.has(id)});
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
  if(path === '/sessions' || path === '/projects/fixture/sessions') return json(rows);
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

  // While a task runs another session opens for reading, and can be continued:
  // the task keeps its runtime.
  running.add(charlie.id);
  for(const client of clients) if(client.id === charlie.id) send(client,{type:'state',running:true});
  await two.locator('.btn-stop').first().waitFor({timeout:10000});
  await pick(two,alpha);
  await two.getByRole('button',{name:'Continue this session',exact:true}).click();
  await shows(two,alpha.id);
  await two.locator('.message-input').waitFor({timeout:10000});
  assert.deepEqual(asked.splice(0),[[alpha.id,'when_free']]);
  assert.equal(terminal,alpha.id);
  console.log('The terminal follows the page that leads it, and only that one');
} finally {await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
