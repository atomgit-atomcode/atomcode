// Real WebUI, synthetic HTTP/SSE. No user config, daemon or model requests.
import { e2eLaunch } from './e2e-launch.mjs';
import {createServer} from 'node:http';
import {readFile} from 'node:fs/promises';
import {resolve,extname} from 'node:path';
import assert from 'node:assert/strict';
const root=resolve(import.meta.dirname,'../dist');
const meta={id:'mode-fixture',name:'Mode fixture',working_dir:'/fixture',project_hash:'fixture',created_at:1700000000,updated_at:1700000000,message_count:2};
const other={...meta,id:'mode-other',name:'Other fixture'};
const rows=[meta,other];
const history=id=>[{role:'user',content:'Mode question'},{role:'assistant',content:id===meta.id?'Mode answer':'Other answer'}];
// The embedded terminal and a second live hub coexist with independent /chat.
const liveModes=new Map([[meta.id,'build'],[other.id,'plan']]);
const models=[
 {provider:'fast',model:'fast-wire',provider_type:'openai',effort_applicable:true,effort_levels:['low'],reasoning_effort:'low',context_window:128000},
 {provider:'deep',model:'deep-wire',provider_type:'openai',effort_applicable:true,effort_levels:['low','high'],reasoning_effort:'low',context_window:128000},
];
let bindings={plan:{},build:{}};
let mode='build';let reject=false;let modeRequests=0;let saved=0;const chats=[];const modeInputs=[];
const choices=models.map(m=>({id:m.provider,label:m.model+' · '+m.provider,effort_levels:m.effort_levels}));
const server=createServer(async(req,res)=>{
 const url=new URL(req.url,'http://localhost'), path=url.pathname;
 const json=value=>{res.setHeader('Content-Type','application/json');res.end(JSON.stringify(value));};
 const body=async()=>{let value='';for await(const chunk of req)value+=chunk;return JSON.parse(value||'{}');};
 if(path==='/config/modes'){
  if(req.method==='POST'){bindings=await body();saved++;}
  return json({bindings,models:choices,reasoning_effort_levels:['low','medium','high']});
 }
 if(path==='/chat'){
  const input=await body();chats.push(input);
  res.writeHead(200,{'Content-Type':'text/event-stream'});
  for(const event of [{type:'runtime_info',provider:input.provider,model:models.find(m=>m.provider===input.provider)?.model}, {type:'text',content:'Turn reply '+chats.length}, {type:'done',session_id:meta.id,stop_reason:'completed'}])res.write('data: '+JSON.stringify(event)+'\n\n');
  return res.end();
 }
 if(path==='/approval_mode'){
  if(req.method==='GET')return json({ok:true,mode:url.searchParams.get('independent')==='true'?'build':liveModes.get(url.searchParams.get('session_id')??meta.id)});
  const input=await body();modeRequests++;modeInputs.push(input);
  if(reject)return json({ok:false,mode,error:'Stop the current task before changing a mode-bound model'});
  let selection;
  const binding=bindings[input.mode];
  if(binding&&(binding.model||binding.reasoning_effort)){
   const selected=binding.model??input.current_model?.model;
   selection={model:selected,reasoning_effort:binding.reasoning_effort??models.find(m=>m.provider===selected)?.reasoning_effort??null};
  }else if(input.mode==='build'&&input.previous_mode==='plan')selection=input.return_model;
  mode=input.mode;
  if(!input.independent)liveModes.set(input.session_id??meta.id,mode);
  return json({ok:true,mode,applied_to:input.independent?'next_chat':'live',...(selection?{selection}:{})});
 }
 if(path==='/project')return json({working_dir:'/fixture',project_hash:'fixture'});
 if(path==='/config')return json({providers:[],notifications:{enabled:false}});
 if(path==='/models')return json(models);
 if(path==='/live/switch_session')return json({ok:true,session_id:(await body()).session_id});
 if(path==='/live'){
  const id=url.searchParams.get('session_id')??meta.id;
  res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-store'});
  for(const event of [{type:'snapshot',session_id:id,project_hash:'fixture',working_dir:'/fixture',provider:'fast',model:'fast-wire',mode:liveModes.get(id),messages:history(id)}, {type:'state',running:false}])res.write('data: '+JSON.stringify(event)+'\n\n');
  return;
 }
 const row=rows.find(r=>r.id===path.split('/').pop())??meta;
 if(path.endsWith('/activity'))return json({activity:null,opens_in_place:false,in_terminal:false});
 if(path.startsWith('/sessions/resolve/'))return json(row);
 if(path.startsWith('/projects/fixture/sessions/')&&!path.endsWith('/transcript'))return json({...row,messages:history(row.id)});
 if(path.endsWith('/transcript'))return json({session_id:meta.id,turns:[]});
 if(path==='/live/mode')return json({mode});
 if(path==='/live/session')return json({success:true,session_id:meta.id});
 if(path==='/sessions'||path==='/projects/fixture/sessions')return json(rows);
 if(path==='/projects'||path==='/skills'||path==='/chat/active')return json([]);
 try{const file=resolve(root,path==='/'?'index.html':'.'+path);if(!file.split('\\').join('/').startsWith(root.split('\\').join('/') + '/'))throw new Error('path');res.setHeader('Content-Type',({'.html':'text/html','.js':'text/javascript','.css':'text/css'})[extname(file)]??'application/octet-stream');res.end(await readFile(file));}
 catch{res.writeHead(404);res.end();}
});
await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
const browser=await e2eLaunch({executablePath:process.env.CONTEXT_BROWSER??'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
try{
 // Hold the startup Build response until the Auto switch is pending or confirmed.
 const waitForResponse = (gate, method) => Promise.race([
  gate.promise,
  new Promise((_, reject) => setTimeout(() => reject(new Error(`Missing ${method} /approval_mode response`)), 30000).unref()),
 ]);
 for (const pending of [true, false]) {
  mode='build'; chats.length=0;
  const page=await browser.newPage();
  await page.addInitScript(()=>localStorage.setItem('atomcode.lang','en'));
  const startup=Promise.withResolvers(), change=Promise.withResolvers();
  await page.route('**/approval_mode*',async route=>{
   if(route.request().method()==='GET' && !new URL(route.request().url()).searchParams.has('session_id'))return route.continue();
   const response=await route.fetch();
   const gate=route.request().method()==='GET'?startup:change;
   gate.resolve(async()=>{
    const finished=page.waitForEvent('requestfinished',request=>request===route.request());
    await route.fulfill({response});
    await finished;
    await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
   });
  });
  await page.goto(`http://127.0.0.1:${server.address().port}/?sync=0&session=mode-fixture`);
  await page.getByText('Mode answer',{exact:true}).waitFor();
  const releaseStartup=await waitForResponse(startup,'GET');
  const trigger=page.locator('.mode-selector-trigger');
  await trigger.click();
  await page.locator('.mode-item').filter({hasText:'Auto-approve everything'}).click();
  const confirm=await waitForResponse(change,'POST');
  assert.equal(mode,'bypass');
  assert.equal(modeInputs.at(-1).independent,true);
  assert.equal(modeInputs.at(-1).session_id,meta.id);
  assert.equal(liveModes.get(meta.id),'build','the terminal keeps its mode');
  assert.equal(liveModes.get(other.id),'plan','the other runtime keeps its mode');
  if (!pending) await confirm();
  await releaseStartup();
  assert.equal(await trigger.isDisabled(),pending);
  assert.equal(await trigger.locator('.model-selector-label').innerText(),'Auto');
  if (pending) await confirm();
  assert.equal(await trigger.locator('.model-selector-label').innerText(),'Auto');
  assert.equal(modeInputs.at(-1)?.persist,false,'Auto mode stays scoped to the conversation');
  assert.equal(await page.getByText('saved it as the default',{exact:false}).count(),0);
  await page.locator('.message-input').fill('First turn after switching');
  await page.locator('.message-input').press('Enter');
  await page.getByText('Turn reply 1',{exact:true}).waitFor();
  assert.equal(chats[0].approval_mode,'bypass');
  await page.close();
 }
 // Leave A during a pending POST, re-enter A, then finish the old request.
 for(const sync of [false,true]) for(const failure of [false,true]){
  const page=await browser.newPage({viewport:{width:1200,height:900}});
  await page.addInitScript(()=>{
   localStorage.setItem('atomcode.lang','en');
   localStorage.setItem('atomcode.onboarding.done','1');
   localStorage.setItem('atomcode.sidebar.view.v1','flat');
  });
  const pending=Promise.withResolvers(), release=Promise.withResolvers();
  await page.route('**/approval_mode',async route=>{
   if(route.request().method()!=='POST')return route.continue();
   const input=route.request().postDataJSON();
   if(input.mode!=='bypass')return route.continue();
   pending.resolve(input);
   await release.promise;
   await route.fulfill({json:failure?{ok:false,mode:'build',error:'late rejection'}:{ok:true,mode:'bypass',applied_to:sync?'live':'next_chat'}});
  });
  await page.goto(`http://127.0.0.1:${server.address().port}/?sync=${Number(sync)}&session=${meta.id}`);
  const trigger=page.locator('.mode-selector-trigger');
  const ready=async (answer,label)=>{
   await page.getByText(answer,{exact:true}).waitFor();
   await page.waitForFunction(expected=>{
    const button=document.querySelector('.mode-selector-trigger');
    return button && !button.disabled && button.querySelector('.model-selector-label')?.textContent===expected;
   },label);
  };
  await ready('Mode answer','Build');
  await trigger.click();
  await page.locator('.mode-item').filter({hasText:'Auto-approve everything'}).click();
  const input=await waitForResponse(pending,'POST');
  assert.equal(input.independent,!sync);
  assert.equal(input.session_id,meta.id);
  assert.equal(await trigger.isDisabled(),true);
  const pick=row=>page.locator('.session-item-main').filter({hasText:row.name}).click();
  await pick(other);
  await ready('Other answer',sync?'Plan':'Build');
  await pick(meta);
  await ready('Mode answer','Build');
  const finished=page.waitForEvent('requestfinished',req=>req.method()==='POST'&&req.url().endsWith('/approval_mode'));
  release.resolve();
  await finished;
  await page.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done))));
  assert.equal(await trigger.locator('.model-selector-label').innerText(),'Build');
  assert.equal(await page.getByText(/late rejection/).count(),0);
  await page.locator('.message-input').fill('Send is unlocked');
  await page.waitForFunction(()=>document.querySelector('.btn-send:not([disabled])'));
  if(sync){
   await trigger.click();
   await page.locator('.mode-item').filter({has:page.locator('.model-item-model',{hasText:/^Plan$/})}).click();
   await ready('Mode answer','Plan');
   assert.equal(liveModes.get(meta.id),'plan');
   liveModes.set(meta.id,'build');
  }
  await page.close();
 }
 for(const width of [1200,390]){
  bindings={plan:{},build:{}};mode='build';reject=false;chats.length=0;
  const page=await browser.newPage({viewport:{width,height:900}});
  const errors=[];page.on('pageerror',error=>errors.push(error.message));
  await page.addInitScript(()=>localStorage.setItem('atomcode.lang','en'));
  await page.goto(`http://127.0.0.1:${server.address().port}/?sync=0&session=mode-fixture`);
  await page.getByText('Mode answer',{exact:true}).waitFor();
  const selectMode=async label=>{
    const expected=label.toLowerCase();
    const response=expected!==mode?page.waitForResponse(response=>response.url().endsWith('/approval_mode')&&response.request().method()==='POST'&&response.request().postDataJSON().mode===expected):null;
    await page.locator('.message-input').focus();
    await page.locator('.mode-selector-trigger').click();
    await page.locator('.mode-item').filter({has:page.locator('.model-item-model',{hasText:new RegExp('^'+label+'$')})}).click();
    if(response)await response;
  };
  await selectMode('Plan');
  await page.waitForFunction(()=>document.querySelector('.mode-selector .model-selector-label')?.textContent==='Plan');
  assert.equal(modeInputs.at(-1)?.persist,true,'Plan saves as the startup default');
  await page.locator('.session-switch-notice').getByText('Switched to Plan and saved it as the default',{exact:false}).waitFor();
  assert.match(await page.locator('.model-selector-trigger').last().innerText(),/fast-wire/);
  await selectMode('Build');
  await page.locator('.message-input').focus();
  await page.locator('.mode-selector-trigger').click();
  await page.getByRole('button',{name:'Configure mode models…',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'Models by mode'});
  await dialog.waitFor();
  const plan=dialog.locator('fieldset').first();
  await plan.locator('select').first().selectOption('deep');
  await plan.locator('select').last().selectOption('high');
  // The light model exposes only low; switching the model resets old high.
  await plan.locator('select').first().selectOption('fast');
  assert.equal(await plan.locator('option[value="high"]').count(),0);
  await plan.locator('select').first().selectOption('deep');
  await plan.locator('select').last().selectOption('high');
  await dialog.screenshot({path:`/tmp/atomcode-mode-settings-${width}.png`});
  await dialog.getByRole('button',{name:'Save',exact:true}).click();
  await dialog.waitFor({state:'detached'});assert(saved>0);
  await selectMode('Plan');
  await page.waitForFunction(()=>document.querySelector('.model-selector-trigger:last-child')?.textContent?.includes('deep-wire') || [...document.querySelectorAll('.model-selector-trigger')].some(el=>el.textContent.includes('deep-wire')));
  await page.getByText('plan · deep · reasoning effort high',{exact:false}).waitFor();
  for(const turn of [1,2]){
    await page.locator('.message-input').fill('Bound turn '+turn);
    await page.locator('.message-input').press('Enter');
    await page.getByText('Turn reply '+turn,{exact:true}).waitFor();
    await page.waitForFunction(()=>!document.querySelector('.btn-stop'));
    assert.equal(chats.at(-1).provider,'deep');
    assert.equal(chats.at(-1).reasoning_effort,'high');
  }
  // Manual selection is a temporary override until the next real mode transition.
  await page.locator('.message-input').focus();
  await page.locator('.model-selector-trigger').filter({hasText:'deep-wire'}).click();
  await page.locator('.model-effort-name').click();
  await page.locator('.model-item').filter({hasText:/^fast-wire$/}).click();
  await page.locator('.model-effort-panel').waitFor();
  await page.waitForFunction(()=>[...document.querySelectorAll('.model-selector-trigger')].some(el=>el.textContent.includes('fast-wire')));
  // Same-mode selection does not reapply bindings or issue another request.
  const before=modeRequests;
  await page.keyboard.press('Escape'); // on a phone the open card covers the row above it
  await selectMode('Plan');assert.equal(modeRequests,before);
  await selectMode('Build');
  await page.waitForFunction(()=>[...document.querySelectorAll('.model-selector-trigger')].some(el=>el.textContent.includes('fast-wire')));
  await page.waitForFunction(()=>document.querySelector('.mode-selector .model-selector-label')?.textContent==='Build');
  reject=true;
  await selectMode('Plan');
  await page.getByText(/Mode switch failed:.*Stop the current task/).waitFor();
  assert.equal(mode,'build');
  await page.screenshot({path:`/tmp/atomcode-mode-bindings-${width}.png`});
  assert.deepEqual(errors,[]);
  await page.close();
 }
 console.log('Mode settings, effort choices, Plan/Build binding, same-mode no-op and rejection feedback passed at 1200/390px');
}finally{await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
