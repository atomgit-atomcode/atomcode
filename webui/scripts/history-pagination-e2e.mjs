// Real WebUI against a bounded synthetic server. No user/provider data.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root = resolve(import.meta.dirname, '../dist');
const id = 'history-pages';
const meta = { id, name:'Paged history', working_dir:'/fixture', project_hash:'fixture', created_at:1700000000000, updated_at:1700000000001, message_count:50 };
const full = Array.from({length:25}, (_,i) => [
  {role:'user',content:`PAGE_PROMPT_${i}`, source_seq:i*4+2, created_at:1700000000000+i*1000},
  {role:'assistant',content:`PAGE_ANSWER_${i}`,created_at:1700000000000+i*1000},
]).flat();
const browse = {...meta,id:'read-only-pages',name:'Paged reader'};
const browseFull = full.map(message=>({...message,content:message.content.replace('PAGE_','BROWSE_')}));
const cursor = before => before > 0 ? {session:`fixture/${id}`,before,digest:`fixture-${before}`} : undefined;
let clients = new Set();
let pages = [];
let transcriptReads = 0;
let hold = null;
let pending = null;
let expire = false;
const retainedTodos = [{content:"Retained task from before compaction",status:"in_progress"}];
const snapshot = () => ({todo_state:retainedTodos,type:'snapshot',session_id:id,session_name:meta.name,project_hash:'fixture',working_dir:'/fixture',provider:'fixture',model:'fixture',mode:'build',messages:full.slice(34),history_older:cursor(34)});
const server = createServer(async (req,res) => {
  const url = new URL(req.url,'http://localhost');
  const path = url.pathname;
  const json = data => {res.setHeader('Content-Type','application/json');res.end(JSON.stringify(data));};
  if (path === '/live/switch_session') return json({ok:true,session_id:meta.id});
  if(path==='/live') {
    assert.equal(url.searchParams.get('recent'),'true');
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store'});
    res.write(`data: ${JSON.stringify(snapshot())}\n\ndata: {"type":"state","running":false}\n\n`);
    clients.add(res);req.on('close',()=>clients.delete(res));return;
  }
  if(path===`/projects/fixture/sessions/${browse.id}`) {
    const c=url.searchParams.get('before');
    const end=c?JSON.parse(c).before:34;
    const start=c?Math.max(0,end-16):34;
    return json({...browse,messages:browseFull.slice(start,c?end:50),history_older:start?{session:`fixture/${browse.id}`,before:start,digest:`browse-${start}`}:undefined});
  }
  if(path===`/projects/fixture/sessions/${id}`) {
    const before = url.searchParams.get('before');
    if(before) {
      const c=JSON.parse(before);assert.equal(c.session,`fixture/${id}`);pages.push(c.before);
      if(expire) { res.statusCode=409;return json({code:"history_changed",error:"History changed; reopen the session to refresh its history"}); }
      const start=Math.max(0,c.before-16);
      const answer=()=>json({...meta,messages:full.slice(start,c.before),history_older:cursor(start)});
      if(hold) {pending=answer;hold();return;} return answer();
    }
    assert.equal(url.searchParams.get('recent'),'true');
    return json({...meta,messages:full.slice(34),history_older:cursor(34),todo_state:retainedTodos});
  }
  if(path==='/project')return json({working_dir:'/fixture',project_hash:'fixture'});
  if(path==='/config')return json({providers:[],notifications:{enabled:false}});
  if(path==='/models')return json([{name:'fixture',model:'fixture',provider:'fixture',effort_levels:[]}]);
  if(path.startsWith('/sessions/resolve/'))return json(path.endsWith(browse.id)?browse:meta);
  if(path.endsWith('/transcript')){transcriptReads++;return json({session_id:id,turns:[]});}
  if(path==='/live/mode')return json({mode:'build'});
  if(path==='/live/session')return json({success:true,session_id:id});
  if(path==='/chat/active')return json([]);
  if(path==='/sessions'||path==='/projects/fixture/sessions')return json([meta,browse]);
  if(path==='/projects'||path==='/skills'||path.startsWith('/workbench/'))return json([]);
  try {
    const file=resolve(root,path==='/'?'index.html':'.'+path);if(!file.split('\\').join('/').startsWith(root.split('\\').join('/') + '/'))throw Error('path');
    res.setHeader('Content-Type',({'.html':'text/html','.js':'text/javascript','.css':'text/css'})[extname(file)]??'application/octet-stream');res.end(await readFile(file));
  }catch{res.writeHead(404);res.end();}
});
await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
const browser=await e2eLaunch({executablePath:process.env.CONTEXT_BROWSER??'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const emit=e=>{for(const c of clients)c.write(`data: ${JSON.stringify(e)}\n\n`);};
const errors=[];
try {
  const page=await browser.newPage({viewport:{width:1200,height:900}});
  page.on('pageerror',e=>errors.push(e.message));
  await page.addInitScript(()=>{localStorage.setItem('atomcode.sidebar.view.v1','flat');localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
  const base = `http://127.0.0.1:${server.address().port}`;
  const history = await browser.newPage({viewport:{width:1200,height:900}});
  history.on('pageerror',e=>errors.push(e.message));
  await history.addInitScript(()=>{
    localStorage.setItem('atomcode.sidebar.view.v1','flat');
    localStorage.setItem('atomcode.lang','en');
    localStorage.setItem('atomcode.onboarding.done','1');
  });
  // Metadata, empty history, unavailable history and a failed refresh are
  // separate states. Retrying never submits a draft or repeats discovery.
  let releaseMetadata;
  const metadataReady = new Promise(resolve=>releaseMetadata=resolve);
  await history.route('**/sessions/resolve/**',async route=>{await metadataReady;await route.continue();});
  const reads = [];
  const commands = [];
  history.on('request',request=>{
    const path = new URL(request.url()).pathname;
    if (['/chat/active','/chat','/live/message','/live/switch_session'].includes(path)) commands.push(path);
  });
  let fail = true;
  await history.route(`**/projects/fixture/sessions/${id}?recent=true`,route=>{
    reads.push(route.request().method());
    return fail ? route.fulfill({status:500,json:{error:'offline'}}) : route.continue();
  });
  await history.route(`**/projects/fixture/sessions/${browse.id}?recent=true`,route=>
    route.fulfill({json:{...browse,messages:[]}}));
  await history.goto(`${base}/?session=${id}`,{waitUntil:'domcontentloaded'});
  await history.getByRole('status',{name:'Loading session details…'}).waitFor();
  assert.equal(await history.locator('.chat-landing').count(),0);
  releaseMetadata();
  const failure = history.locator('.initial-history-error');
  await failure.getByText('Could not load the conversation. Please retry.').waitFor();
  assert.equal(await failure.getAttribute('role'),'alert');
  assert.equal(await history.locator('.chat-landing').count(),0);
  await history.locator('.message-input').fill('KEEP THIS DRAFT');
  fail = false;
  await failure.getByRole('button',{name:'Retry',exact:true}).click();
  await history.getByText('PAGE_ANSWER_24',{exact:true}).waitFor();
  assert.equal(await history.locator('.message-input').inputValue(),'KEEP THIS DRAFT');
  assert.deepEqual(reads,['GET','GET']);
  assert.deepEqual(commands,['/chat/active']);
  await history.locator('.message-input').fill('');
  await history.locator('.todo-progress-head').click();
  await history.locator('.todo-progress-list').getByText(retainedTodos[0].content,{exact:true}).waitFor();
  const select = name => history.locator('.session-item-main').filter({hasText:name}).click();
  await select(browse.name);
  await history.locator('.chat-landing').waitFor();
  assert.equal(await failure.count(),0);
  fail = true;
  await select(meta.name);
  await failure.getByText('Could not refresh the conversation. Showing cached messages.').waitFor();
  assert.equal(await failure.getAttribute('role'),'status');
  await history.getByText('PAGE_ANSWER_24',{exact:true}).waitFor();
  fail = false;
  const refreshed = history.waitForResponse(response=>response.url().includes(`/sessions/${id}?recent=true`) && response.ok());
  await failure.getByRole('button',{name:'Refresh history',exact:true}).click();
  await refreshed;
  await failure.waitFor({state:'detached'});
  assert.deepEqual(reads,['GET','GET','GET','GET']);
  assert.deepEqual(commands,['/chat/active','/chat/active','/chat/active']);
  await history.close();

  await page.goto(`${base}/?sync=1&session=${id}`);
  await page.locator('.message-input').waitFor();
  await page.getByText('PAGE_ANSWER_24',{exact:true}).waitFor();
  const todoPanel = page.locator('.todo-progress-panel');
  await todoPanel.locator('.todo-progress-head').click();
  await todoPanel.getByText(retainedTodos[0].content,{exact:true}).waitFor();
  const staleSeed = [
    {role:'assistant',tool_calls:[{id:'old-plan',name:'todowrite',arguments:JSON.stringify({todos:retainedTodos})}]},
    {role:'tool',tool_result:{call_id:'old-plan',success:true,summary:''}},
    {role:'assistant',tool_calls:[{id:'old-preview',name:'todowrite',arguments:'{"action":"add","content":"Unsettled old task"}'}]},
  ];
  emit({...snapshot(),todo_state:[],history_seed:staleSeed});
  await todoPanel.waitFor({state:'hidden'});
  emit(snapshot());
  await todoPanel.waitFor();
  assert.equal(await page.getByText('PAGE_PROMPT_0',{exact:true}).count(),0);
  assert.equal(pages.length,0,'no eager older-page fetch');
  // Composer arrows recall the loaded user turns without submitting anything.
  const input=page.locator('.message-input');
  const value=async expected=>{await page.waitForFunction(expected=>document.querySelector('.message-input')?.value===expected,expected);};
  await input.fill('UNSENT_DRAFT');
  await input.press('ArrowUp');await value('PAGE_PROMPT_24');
  await page.waitForFunction(()=>document.querySelector('.message-input')?.selectionStart==='PAGE_PROMPT_24'.length);
  await input.press('ArrowUp');await value('PAGE_PROMPT_23');
  await input.press('ArrowDown');await value('PAGE_PROMPT_24');
  await input.press('ArrowDown');await value('UNSENT_DRAFT');
  // Returning to the draft must start a fresh browse on the next Up.
  await input.press('ArrowUp');await value('PAGE_PROMPT_24');
  await input.fill('EDITED_DRAFT');
  await input.press('ArrowDown');await value('EDITED_DRAFT');
  await input.fill('first line\nsecond line');
  await input.evaluate(el=>el.setSelectionRange(el.value.length,el.value.length));
  await input.press('ArrowUp');await value('first line\nsecond line');
  await input.evaluate(el=>el.setSelectionRange(0,0));
  await input.press('ArrowUp');await value('PAGE_PROMPT_24');
  await input.press('ArrowDown');await value('first line\nsecond line');
  await input.fill('IME_DRAFT');
  await input.evaluate(el=>el.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowUp',isComposing:true,bubbles:true,cancelable:true})));
  assert.equal(await input.inputValue(),'IME_DRAFT');
  const draftMeasurements = await input.evaluate(async el=>{
    const measure = Object.getOwnPropertyDescriptor(Element.prototype,'scrollHeight').get;
    let reads = 0;
    Object.defineProperty(el,'scrollHeight',{configurable:true,get(){reads++;return measure.call(this);}});
    const commit = async (value,composing)=>{
      el.value = value;
      reads = 0;
      el.dispatchEvent(new InputEvent('input',{bubbles:true,isComposing:composing,inputType:'insertCompositionText'}));
      const measured = reads;
      await new Promise(requestAnimationFrame);
      return [measured,el.value];
    };
    try {
      el.dispatchEvent(new CompositionEvent('compositionstart',{bubbles:true}));
      const draft = await commit('IME_DRAFTzhong',true);
      el.dispatchEvent(new CompositionEvent('compositionend',{bubbles:true,data:'中'}));
      return [draft,await commit('IME_DRAFT中',false)];
    } finally {delete el.scrollHeight;}
  });
  assert.deepEqual(draftMeasurements,[[1,'IME_DRAFTzhong'],[1,'IME_DRAFT中']],'one resize per input preserves IME drafts and commits');
  await input.fill('/mo');
  await page.locator('.slash-popover').waitFor();
  await input.press('ArrowUp');assert.equal(await input.inputValue(),'/mo');
  await input.press('Escape');
  await input.fill('');
  assert.equal(pages.length,0,'recall never fetches or submits a turn');

  // Hold the old page, append a live reply, then release. It must survive.
  let requested;const waiting=new Promise(resolve=>requested=resolve);hold=requested;
  for (let attempt=0;attempt<20 && !pending;attempt++) {
    await page.locator('.messages-container').last().evaluate(el=>{el.scrollTop=0;el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true}));});
    await page.waitForTimeout(100);
  }
  await waiting;
  await page.waitForTimeout(400);
  const loading=page.locator('.history-loading').first();
  await loading.waitFor();
  assert.equal((await loading.textContent()).trim(),'','loading has no floating text');
  const loadingBox=await loading.boundingBox();
  const firstUserBox=await page.locator('.user-message-wrapper').first().boundingBox();
  assert.ok(loadingBox && firstUserBox && loadingBox.y+loadingBox.height<=firstUserBox.y+1,'loading owns a row and does not cover the prompt');
  emit({type:'user',text:'LIVE_PROMPT\nSECOND_LINE'});emit({type:'state',running:true});emit({type:'text',content:'LIVE_REPLY_SURVIVES'});
  await page.getByText('LIVE_REPLY_SURVIVES',{exact:true}).waitFor();
  emit({type:'tool_start',id:'update-restored',name:'todowrite',arguments:{action:'update',id:1,status:'completed'}});
  emit({type:'tool_result',id:'update-restored',name:'todowrite',output:'Updated task',success:true});
  await todoPanel.locator('.todo-progress-head').click();
  await todoPanel.locator('.todo-progress-item.completed').getByText(retainedTodos[0].content,{exact:true}).waitFor();
  await input.fill('RUNNING_DRAFT');
  await input.press('ArrowUp');await value('LIVE_PROMPT\nSECOND_LINE');
  await page.waitForFunction(()=>document.querySelector('.message-input')?.selectionStart===0);
  await input.evaluate(el=>el.setSelectionRange(el.value.length,el.value.length));
  await input.press('ArrowDown');await value('RUNNING_DRAFT');
  await page.waitForFunction(()=>document.querySelector('.message-input')?.selectionStart==='RUNNING_DRAFT'.length);
  await input.fill('');
  pending();pending=null;hold=null;
  await page.waitForTimeout(600);
  assert.equal(pages.length,1,'one request in flight');
  assert.equal(await page.locator('.history-loading').count(),0,'loading ends when the request completes');
  assert.equal(await page.getByText('LIVE_REPLY_SURVIVES',{exact:true}).count(),1);
  // Scroll through local mounted windows and server pages to the oldest turn.
  for(let i=0;i<25 && !await page.getByText('PAGE_PROMPT_0',{exact:true}).count();i++) {
    await page.locator('.messages-container').last().evaluate(el=>{el.scrollTop=0;el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true}));});
    await page.waitForTimeout(550);
  }
  await page.getByText('PAGE_PROMPT_0',{exact:true}).waitFor();
  assert.deepEqual(pages,[34,18,2]);
  assert.equal(await page.getByText('PAGE_PROMPT_0',{exact:true}).count(),1);
  const exhaustedPages=pages.length;
  for(let i=0;i<3;i++) {
    await page.locator('.messages-container').last().evaluate(el=>{el.scrollTop=0;el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true}));});
    await page.waitForTimeout(150);
  }
  const exhaustedReads=transcriptReads;
  await page.locator('.messages-container').last().evaluate(el=>el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true})));
  await page.waitForTimeout(200);
  assert.equal(pages.length,exhaustedPages,'no native reads after oldest page');
  assert.equal(transcriptReads,exhaustedReads,'empty transcript index is not fetched repeatedly');
  assert.equal(await page.getByRole('button',{name:'Load earlier messages',exact:true}).count(),0);
  emit(snapshot());
  await page.waitForTimeout(300);
  assert.equal(await page.getByText('PAGE_PROMPT_0',{exact:true}).count(),1,'reconnect retained already fetched pages');
  // A replacement snapshot cancels an older read; its late response cannot
  // splice a stale window into the refreshed view.
  await page.reload();
  await page.getByText('PAGE_ANSWER_24',{exact:true}).waitFor();
  let started;const oldRead=new Promise(resolve=>started=resolve);hold=started;
  for (let attempt=0;attempt<20 && !pending;attempt++) {
    await page.locator('.messages-container').last().evaluate(el=>{el.scrollTop=0;el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true}));});
    await page.waitForTimeout(100);
  }
  await oldRead;
  emit(snapshot());
  await page.waitForTimeout(250);
  pending();pending=null;hold=null;
  await page.waitForTimeout(550);
  assert.equal(await page.getByText('PAGE_PROMPT_9',{exact:true}).count(),0,'late page was ignored');
  // A rejected cursor is a paging status, never a chat message or retry loop.
  expire=true;
  for(let i=0;i<15 && !await page.locator('.history-page-error').count();i++) {
    await page.locator('.messages-container').last().evaluate(el=>{el.scrollTop=0;el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true}));});
    await page.waitForTimeout(150);
  }
  await page.getByRole('button',{name:'Refresh history',exact:true}).waitFor();
  assert.equal(await page.getByText('Error: History changed; reopen the session to refresh its history',{exact:true}).count(),0);
  const failedRequests=pages.length;
  for(let i=0;i<3;i++) {
    await page.locator('.messages-container').last().evaluate(el=>el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true})));
    await page.waitForTimeout(150);
  }
  assert.equal(pages.length,failedRequests,'invalid cursor is not retried on every scroll');
  emit({type:'user',text:'LIVE_AFTER_CONFLICT'});
  emit({type:'text',content:'CONFLICT_REPLY_SURVIVES'});
  await page.getByText('CONFLICT_REPLY_SURVIVES',{exact:true}).waitFor();
  expire=false;
  await page.getByRole('button',{name:'Refresh history',exact:true}).click();
  await page.getByText('PAGE_ANSWER_24',{exact:true}).waitFor();
  assert.equal(await page.locator('.history-page-error').count(),0,'fresh snapshot clears paging error');
  emit({type:'state',running:true});
  await page.waitForTimeout(200);
  await page.locator('.session-item-main').filter({hasText:browse.name}).click();
  await page.getByText('BROWSE_ANSWER_24',{exact:true}).waitFor();
  assert.equal(await page.getByText('BROWSE_PROMPT_0',{exact:true}).count(),0);
  for(let i=0;i<6 && !await page.getByText('BROWSE_PROMPT_0',{exact:true}).count();i++) {
    await page.locator('.messages-container').last().evaluate(el=>{el.scrollTop=0;el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true}));});
    await page.waitForTimeout(200);
  }
  await page.getByText('BROWSE_PROMPT_0',{exact:true}).waitFor();
  assert.equal(await page.getByText('BROWSE_PROMPT_0',{exact:true}).count(),1);
  assert.deepEqual(errors,[]);
  console.log('PASS: recent-only bootstrap, ordered lazy pages, no duplicates, live output preserved');
} finally {
  for(const c of clients)c.end();await browser.close();server.closeAllConnections();server.close();
}
