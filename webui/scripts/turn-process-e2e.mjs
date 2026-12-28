// Exercise production WebUI using synthetic events, never user sessions/providers.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root=resolve(import.meta.dirname,'../dist');
const id='turn-process';
const meta={id,name:'Turn process',working_dir:'/fixture',project_hash:'fixture',created_at:1700000000000,updated_at:1700000004000,message_count:4};
const historicSearch='Title: History source\nURL: https://example.com/history';
const untitledUrl='https://docs.example.com/guide?lang=en#start';
const liveSearch=`Title: Live source\nURL: https://example.com/live\nTitle: Missing source\nURL: https://example.com/missing\nTitle: ${untitledUrl}\nURL: ${untitledUrl}`;
const full=[
  {role:'user',content:'HISTORY_REQUEST',source_seq:2,created_at:1700000000000},
  {role:'assistant',content:'HISTORY_PROCESS',tool_calls:[{id:'read-history',name:'web_search',arguments:'{}'}]},
  {role:'tool',content:historicSearch,tool_result:{call_id:'read-history',success:true,summary:'Title: History source'}},
  {role:'assistant',content:'HISTORY_FINAL',created_at:1700000004000},
];
const clients=new Set();
let connections=0;
const snapshot=()=>({type:'snapshot',session_id:id,session_name:meta.name,project_hash:'fixture',working_dir:'/fixture',provider:'fixture',model:'fixture',mode:'build',messages:full});
const server=createServer(async(req,res)=>{
  const path=new URL(req.url,'http://localhost').pathname;
  const json=data=>{res.setHeader('Content-Type','application/json');res.end(JSON.stringify(data));};
  if(path==='/live'){
    connections++;
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store'});
    res.write(`data: ${JSON.stringify(snapshot())}\n\ndata: {"type":"state","running":false}\n\n`);
    clients.add(res);req.on('close',()=>clients.delete(res));return;
  }
  if(path.startsWith('/sessions/resolve/'))return json(meta);
  if(path===`/projects/fixture/sessions/${id}`)return json({...meta,messages:full});
  if(path==='/project')return json({working_dir:'/fixture',project_hash:'fixture'});
  if(path==='/config')return json({providers:[],notifications:{enabled:false}});
  if(path==='/models')return json([{name:'fixture',model:'fixture',provider:'fixture',effort_levels:[]}]);
  if(path.endsWith('/transcript'))return json({session_id:id,turns:[]});
  if(path==='/live/mode')return json({mode:'build'});
  if(path==='/live/switch_session')return json({ok:true,session_id:id});
  if(path==='/sessions'||path==='/projects/fixture/sessions')return json([meta]);
  if(path==='/chat/active'||path==='/projects'||path==='/skills'||path.startsWith('/workbench/'))return json([]);
  try{
    const file=resolve(root,path==='/'?'index.html':'.'+path);if(!file.split('\\').join('/').startsWith(root.split('\\').join('/') + '/'))throw Error('path');
    res.setHeader('Content-Type',({'.html':'text/html','.js':'text/javascript','.css':'text/css'})[extname(file)]??'application/octet-stream');res.end(await readFile(file));
  }catch{res.writeHead(404);res.end();}
});
await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
const browser=await e2eLaunch({executablePath:process.env.CONTEXT_BROWSER??'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const emit=event=>{for(const client of clients)client.write(`data: ${JSON.stringify(event)}\n\n`);};
const errors=[];
try {
  const page=await browser.newPage({viewport:{width:1200,height:900}});
  page.on('pageerror',error=>errors.push(error.message));
  await page.addInitScript(()=>{localStorage.setItem('atomcode.sidebar.view.v1','flat');localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
  await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=${id}`);
  await page.getByText('HISTORY_FINAL',{exact:true}).waitFor();
  assert.equal(await page.getByText('HISTORY_PROCESS',{exact:true}).count(),0);
  const historySource=page.getByRole('link',{name:'History source',exact:true});
  await historySource.waitFor();
  assert.equal(await historySource.getAttribute('href'),'https://example.com/history');
  const toggle=page.locator('.turn-process-toggle').first();
  assert.equal(await toggle.getAttribute('aria-expanded'),'false');
  assert.doesNotMatch(await toggle.textContent(),/failed/);
  assert.match(await toggle.textContent(),/4s/,'restored completion time must not be replaced by reconnect time');
  await toggle.click(); await page.getByText('HISTORY_PROCESS',{exact:true}).waitFor();
  await toggle.press('Enter');
  assert.equal(await page.getByText('HISTORY_PROCESS',{exact:true}).count(),0);
  await page.keyboard.press('Control+f');
  await page.locator('.msg-search-input').fill('HISTORY_PROCESS');
  await page.getByText('HISTORY_PROCESS',{exact:true}).waitFor();
  await page.locator('.msg-search-input').press('Escape');
  async function reloadLive(){
    const beforeReload=connections;
    await page.reload(); await page.getByText('HISTORY_FINAL',{exact:true}).waitFor();
    await historySource.waitFor();
    for(let attempt=0;attempt<100 && (connections<=beforeReload || !clients.size);attempt++) await page.waitForTimeout(20);
    assert.ok(connections>beforeReload && clients.size,'reload established a new live subscriber');
  }
  await reloadLive();
  assert.equal(await page.getByText('HISTORY_PROCESS',{exact:true}).count(),0);
  emit({type:'user',text:'LIVE_REQUEST'});
  await page.getByText('LIVE_REQUEST',{exact:true}).waitFor();
  emit({type:'state',running:true});
  emit({type:'text',content:'LIVE_PROCESS'});
  emit({type:'tool_start',id:'read-live',name:'web_search',arguments:'{}'});
  emit({type:'tool_result',id:'read-live',name:'web_search',output:liveSearch,success:true,duration_ms:100});
  emit({type:'tool_start',id:'fetch-live',name:'web_fetch',arguments:'{"url":"https://example.com/missing"}'});
  emit({type:'tool_result',id:'fetch-live',name:'web_fetch',output:'web_fetch: HTTP 404 from https://example.com/redirected',success:false,duration_ms:100});
  emit({type:'provider_retry',message:'RETRY_DIAGNOSTIC_ONE'});
  emit({type:'provider_retry',message:'RETRY_DIAGNOSTIC_TWO'});
  const live=page.locator('.turn-process-toggle').last();
  await live.filter({hasText:/Working.*2 steps.*1 step failed/}).waitFor();
  assert.equal(await page.locator('.tool-list').count(),0,'the steps of a running turn wait behind its row');
  await live.click(); await page.locator('.tool-run-toggle').waitFor();
  await live.click(); await page.locator('.tool-run-toggle').waitFor({state:'detached'});
  await page.getByText('LIVE_PROCESS',{exact:true}).waitFor();
  await page.waitForTimeout(150);
  assert.equal(await page.locator('.btn-stop:visible').count(),1,'Stop remains available during retry');
  assert.equal(await page.locator('.provider-diagnostics:visible').count(),0,'no retry disclosure during the active request');
  assert.equal(await page.getByText('RETRY_DIAGNOSTIC_ONE',{exact:true}).count(),0);
  emit({type:'text',content:'LIVE_FINAL\n\n**Example**: `[Error: missing]`'});
  await page.getByText('LIVE_PROCESS',{exact:true}).waitFor();
  await page.getByText('LIVE_FINAL',{exact:true}).waitFor();
  assert.equal(await page.getByRole('link',{name:'Live source',exact:true}).count(),0);
  await page.locator('.messages-container').last().evaluate(el=>{el.scrollTop=el.scrollHeight;el.dispatchEvent(new Event('scroll'));});
  await page.waitForTimeout(200);
  emit({type:'state',running:false,stop_reason:'stopped'});
  await page.waitForTimeout(300);
  assert.equal(await page.getByText('LIVE_PROCESS',{exact:true}).count(),0);
  await page.getByText('LIVE_FINAL',{exact:true}).waitFor();
  const liveSource=page.getByRole('link',{name:'Live source',exact:true});
  await liveSource.waitFor();
  const example=page.locator('.timeline-message').filter({hasText:'[Error: missing]'});
  await example.locator('strong').filter({hasText:'Example'}).waitFor();
  await example.locator('code').filter({hasText:'[Error: missing]'}).waitFor();
  assert.equal(await example.locator('.msg-copy-btn').count(),1);
  assert.equal(await example.locator('.notice-error').count(),0);
  assert.equal(await example.getByRole('link',{name:'Live source',exact:true}).count(),1);
  assert.equal(await liveSource.getAttribute('href'),'https://example.com/live');
  const untitledSource=page.getByRole('link',{name:'docs.example.com',exact:true});
  assert.equal(await untitledSource.getAttribute('href'),untitledUrl);
  assert.equal(await page.getByRole('link',{name:'Missing source',exact:true}).count(),0);
  await page.screenshot({path:'/tmp/atomcode-turn-process.png',fullPage:true});
  assert.match(await page.locator('.turn-process-toggle').last().textContent(),/1 step failed/);
  await page.locator('.turn-process-toggle').last().click();
  await page.getByText('LIVE_PROCESS',{exact:true}).waitFor();
  const runs=page.locator('.tool-run-toggle');
  assert.match(await runs.first().textContent(),/1 failed/);
  await runs.first().click();
  assert.equal(await runs.first().getAttribute('aria-expanded'),'true');
  await page.locator('.tool-header .tool-annotation.error').filter({hasText:'Failed'}).waitFor();
  const diagnostic=page.locator('.provider-diagnostics').last();
  await diagnostic.locator('summary').click();
  assert.match(await diagnostic.locator('pre').textContent(),/RETRY_DIAGNOSTIC_ONE\nRETRY_DIAGNOSTIC_TWO/);
  emit({type:'user',text:'CANCEL_REQUEST'});emit({type:'state',running:true});
  emit({type:'text',content:'CANCEL_PROCESS'});
  await page.getByText('CANCEL_PROCESS',{exact:true}).waitFor();
  assert.equal(await diagnostic.isVisible(),true,'the previous retry details stay available during the next turn');
  emit({type:'tool_start',id:'cancel-tool',name:'read',arguments:'{}'});
  emit({type:'tool_result',id:'cancel-tool',name:'read',output:'ok',success:true,duration_ms:1});
  emit({type:'tool_start',id:'read-live',name:'read',arguments:'{}'});
  emit({type:'tool_result',id:'read-live',name:'read',output:'ok',success:true,duration_ms:1});
  emit({type:'text',content:'CANCEL_PARTIAL'});
  emit({type:'state',running:false,stop_reason:'cancelled'});
  await page.getByText('CANCEL_PROCESS',{exact:true}).waitFor();
  await page.getByText('CANCEL_PARTIAL',{exact:true}).waitFor();
  const cancelled=page.locator('.turn-process-toggle').last();
  await cancelled.filter({hasText:/Stopped.*2 steps/}).waitFor();
  assert.deepEqual(await page.locator('.msg-notice').allTextContents(),[],'the row says it was stopped');
  assert.equal(await runs.count(),1,'what a stopped turn did waits behind its row');
  await cancelled.click();
  assert.deepEqual(await runs.evaluateAll(nodes=>nodes.map(node=>node.getAttribute('aria-expanded'))),
    ['true','false'],'reusing the first call id in another run must neither hide it nor carry its expansion over');
  emit({type:'user',text:'READ_REQUEST'});emit({type:'state',running:true});
  emit({type:'text',content:'READ_PROCESS\n\n' + Array.from({length:50},(_,i)=>`Reading line ${i}`).join('\n\n')});
  emit({type:'tool_start',id:'read-reading',name:'read',arguments:'{}'});
  emit({type:'tool_result',id:'read-reading',name:'read',output:'ok',success:true,duration_ms:1});
  emit({type:'text',content:'READ_FINAL'});
  await page.getByText('READ_FINAL',{exact:true}).waitFor();
  await page.locator('.messages-container').last().evaluate(el=>{el.dispatchEvent(new WheelEvent('wheel',{deltaY:-120,bubbles:true}));el.scrollTop=0;el.dispatchEvent(new Event('scroll'));});
  await page.waitForTimeout(250);
  emit({type:'state',running:false,stop_reason:'stopped',stats:{
    rounds:3,tool_calls:1,duration_ms:18000,prompt_tokens:60,completion_tokens:30,cached_tokens:0,
  }});
  await page.waitForTimeout(300);
  await page.getByText('READ_PROCESS',{exact:true}).waitFor();
  const read=page.locator('.turn-process-toggle').last();
  assert.equal(await read.getAttribute('aria-expanded'),'false','the steps were not asked for');

  const stats=page.locator('.turn-stats');
  const priorStats=await stats.textContent();
  assert.match(priorStats,/18s/);
  await page.locator('.jump-to-bottom').click();
  assert.equal(await stats.textContent(),priorStats,'scrolling does not reset completed turn stats');
  await read.click();
  assert.equal(await read.getAttribute('aria-expanded'),'true');
  await page.getByText('READ_PROCESS',{exact:true}).waitFor();
  await read.click();
  assert.equal(await page.getByText('READ_PROCESS',{exact:true}).count(),0);

  emit({type:'user',text:'LONG_RETRY'});emit({type:'state',running:true});
  emit({type:'provider_retry',message:'BEFORE_SPLIT'});
  for(let n=0;n<19;n++){
    emit({type:'tool_start',id:'split-'+n,name:'read_file',arguments:'{}'});
    emit({type:'tool_result',id:'split-'+n,name:'read_file',output:'done',success:true,duration_ms:1});
  }
  emit({type:'provider_retry',message:'AFTER_SPLIT'});
  emit({type:'text',content:'SPLIT_FINAL'});
  emit({type:'state',running:false,stop_reason:'stopped'});
  await page.getByText('SPLIT_FINAL',{exact:true}).waitFor();
  const splitDetails=page.locator('.provider-diagnostics').filter({hasText:'BEFORE_SPLIT'});
  await splitDetails.waitFor();
  const lastToggle=page.locator('.turn-process-toggle').last();
  if(await lastToggle.getAttribute('aria-expanded')==='false')await lastToggle.click();
  assert.equal(await splitDetails.count(),1);
  assert.equal(await splitDetails.locator('pre').textContent(),'BEFORE_SPLIT\nAFTER_SPLIT');

  // Looking in on a job is not a step, and does not take the row away.
  emit({type:'user',text:'LOOK_REQUEST'});emit({type:'state',running:true});
  emit({type:'tool_start',id:'look',name:'bash_poll',arguments:'{"job_id":"bg-1"}'});
  const look=page.locator('.turn-process-toggle').last();
  await look.filter({hasText:/^Working(?!.*step)/}).waitFor();
  emit({type:'tool_result',id:'look',name:'bash_poll',output:'status: running',success:true,duration_ms:1});
  await page.waitForTimeout(200);
  await look.filter({hasText:/^Working(?!.*step)/}).waitFor();
  assert.equal(await page.locator('.timeline-message').last().locator('.tool-body').count(),0);
  emit({type:'text',content:'LOOK_FINAL'});emit({type:'state',running:false,stop_reason:'stopped'});
  await page.getByText('LOOK_FINAL',{exact:true}).waitFor();

  // The tool ran the command, and the command failed: the row says so.
  emit({type:'user',text:'EXIT_REQUEST'});emit({type:'state',running:true});
  emit({type:'tool_start',id:'exit',name:'bash',arguments:'{"command":"make"}'});
  emit({type:'tool_result',id:'exit',name:'bash',output:'FAILED_OUTPUT\n[exit code 7]',success:true,duration_ms:1});
  emit({type:'text',content:'EXIT_FINAL'});emit({type:'state',running:false,stop_reason:'stopped'});
  await page.getByText('EXIT_FINAL',{exact:true}).waitFor();
  const exited=page.locator('.turn-process-toggle').last();
  await exited.filter({hasText:/1 step failed/}).waitFor();
  await exited.click();
  await page.locator('.tool-header .tool-annotation.error').filter({hasText:'Exit code 7'}).waitFor();

  // One that worked and printed such a line has not failed.
  emit({type:'user',text:'PRINTED_REQUEST'});emit({type:'state',running:true});
  emit({type:'tool_start',id:'printed',name:'bash',arguments:'{"command":"cat log"}'});
  emit({type:'tool_result',id:'printed',name:'bash',output:'[exit code 7]\n\nplain text\n[exit code 0]',success:true,duration_ms:1});
  emit({type:'text',content:'PRINTED_FINAL'});emit({type:'state',running:false,stop_reason:'stopped'});
  await page.getByText('PRINTED_FINAL',{exact:true}).waitFor();
  const printed=page.locator('.turn-process-toggle').last();
  await printed.waitFor();
  assert.doesNotMatch(await printed.innerText(),/failed/);

  // Cut off in a round of its own: what was said before it can still be copied.
  const complete=full.length;
  full.push({role:'user',content:'CUT_REQUEST',source_seq:20,created_at:1700000100000},
    {role:'assistant',content:'CUT_FINDINGS',tool_calls:[{id:'cut-1',name:'bash',arguments:'{}'}]},
    {role:'tool',content:'ok',tool_result:{call_id:'cut-1',success:true,summary:'ok'}},
    {role:'assistant',content:'',tool_calls:[{id:'cut-2',name:'bash',arguments:'{}'}]});
  await reloadLive();
  await page.getByText('CUT_FINDINGS',{exact:true}).waitFor();
  assert.equal(await page.locator('.tool-list').count(),0);
  assert.equal(await page.locator('.msg-actions-left .msg-copy-btn').count(),2,'one for each turn');
  full.length=complete;

  await page.evaluate(()=>localStorage.setItem('atomcode.processDetail','detailed'));
  await reloadLive();
  async function expandedOutput(intent) {
    const card=page.locator('.tool-body').filter({has:page.getByText(intent,{exact:true})});
    await card.locator('.tool-header').click();
    const result=card.locator('.tool-body-row-content').nth(1); // after the arguments
    await result.waitFor();
    return result;
  }
  emit({type:'user',text:'SUBAGENT_REQUEST'});emit({type:'state',running:true});
  for (const [name,success,output] of [
    ['subagent_codex',true,'## Findings\n\n**Passed** with `check`\n\n<script>throw Error("untrusted")</script>'],
    ['subagent_claude_review',true,'**Reviewed**'],
    ['subagent_failed',false,'**diagnostic**'],
    ['bash',true,'**literal**'],
  ]) {
    emit({type:'tool_start',id:name,name,arguments:JSON.stringify({intent:name})});
    emit({type:'tool_result',id:name,name,output,success,duration_ms:1});
    const result=await expandedOutput(name);
    if (name==='subagent_codex') {
      assert.deepEqual(await result.locator('h2').allTextContents(),['Findings']);
      assert.equal(await result.locator('strong').textContent(),'Passed');
      assert.equal(await result.locator('code').textContent(),'check');
      assert.equal(await result.locator('script').count(),0);
    } else if (name==='subagent_claude_review') {
      assert.deepEqual(await result.locator('strong').allTextContents(),['Reviewed']);
    } else {
      assert.equal(await result.textContent(),output);
    }
  }
  emit({type:'state',running:false,stop_reason:'stopped'});
  emit({...snapshot(),messages:[
    ...full,
    {role:'user',content:'RESTORED_SUBAGENTS'},
    {role:'assistant',content:'',tool_calls:['full','summary'].map(key=>({
      id:key,name:'subagent_codex',arguments:JSON.stringify({intent:'restored_'+key}),
    }))},
    {role:'tool',content:'**Complete**',tool_result:{call_id:'full',success:true,summary:'preview'}},
    {role:'tool',content:'',tool_result:{call_id:'summary',success:true,summary:'**Preview**'}},
    {role:'assistant',content:'RESTORED_FINAL'},
  ]});
  assert.deepEqual(await (await expandedOutput('restored_full')).locator('strong').allTextContents(),['Complete']);
  assert.equal(await (await expandedOutput('restored_summary')).textContent(),'**Preview**');
  await page.evaluate(()=>localStorage.setItem('atomcode.processDetail','standard'));
  await reloadLive();
  const initialRows=await page.locator('.timeline-message').count();
  emit({type:'user',text:'FOLDED_REQUEST'});emit({type:'state',running:true});
  emit({type:'tool_start',id:'ok',name:'read_file',arguments:'{"file_path":"src/a.ts","intent":"Look at the entry"}'});
  const now=page.locator('.conversation-activity');
  await now.getByText('Look at the entry',{exact:true}).waitFor();
  await now.getByText('a.ts',{exact:true}).waitFor();
  emit({type:'tool_result',id:'ok',name:'read_file',output:'ok',success:true,duration_ms:1});
  await now.getByText('Look at the entry',{exact:true}).waitFor({state:'detached'});
  const row=page.locator('.turn-process-toggle').last();
  await row.filter({hasText:/Working.*1 step/}).waitFor();
  assert.equal(await page.locator('.tool-list').count(),0,'no wrapper for a hidden step');
  assert.equal(await page.locator('.timeline-message').count(),initialRows,'no blank assistant row while the steps are away');
  emit({type:'tool_start',id:'poll',name:'bash_poll',arguments:'{"job_id":"bg-2"}'});
  emit({type:'tool_result',id:'poll',name:'bash_poll',output:'compiler failed\nstatus: exited (code 2)',success:true,duration_ms:1});
  emit({type:'tool_start',id:'incomplete',name:'review',arguments:'{}'});
  emit({type:'tool_result',id:'incomplete',name:'review',output:'Code review incomplete',success:false,duration_ms:1});
  emit({type:'tool_start',id:'bad',name:'read_file',arguments:'{}'});
  emit({type:'tool_result',id:'bad',name:'read_file',output:'unreadable',success:false,duration_ms:1});
  await row.filter({hasText:/4 steps.*3 steps failed/}).waitFor();
  assert.equal(await page.locator('.tool-header').count(),0);
  emit({type:'tool_start',id:'asked',name:'bash',arguments:'{"command":"rm x"}'});
  await row.click(); await page.locator('.tool-run-toggle').click();
  await page.getByText('Process exited (2)',{exact:true}).waitFor();
  await page.getByText('Incomplete',{exact:true}).waitFor();
  await page.locator('.tool-header .tool-annotation.error').filter({hasText:'Failed'}).waitFor();
  assert.equal(await page.locator('.tool-header').count(),5);
  emit({type:'state',running:false,stop_reason:'stopped'});
  emit({type:'user',text:'OLD_REPLY'});emit({type:'state',running:true});
  emit({type:'text',content:'OLD_BUFFER'});
  emit({...snapshot(),messages:[]});
  emit({type:'state',running:false});
  emit({type:'error',message:'NO_ACTIVE_ASSISTANT'});
  emit({type:'error',message:'NO_ACTIVE_ASSISTANT'});
  const sessionError=page.locator('.notice-error').filter({hasText:'NO_ACTIVE_ASSISTANT'});
  await sessionError.waitFor();
  await page.waitForTimeout(100);
  assert.equal(await sessionError.count(),1);
  assert.equal(await page.locator('.timeline-message .notice-error').count(),0);
  assert.equal(await page.getByText('OLD_BUFFER',{exact:true}).count(),0);
  assert.deepEqual(errors,[]);
  console.log('PASS: history collapse, keyboard expansion, reload, live process, Web sources, completion and cancellation');
} finally {
  for(const client of clients)client.end(); await browser.close(); server.closeAllConnections(); server.close();
}
