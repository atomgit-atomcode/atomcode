// Exercise production WebUI using synthetic events, never user sessions/providers.
import { e2eLaunch } from './e2e-launch.mjs';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { resolve, extname } from 'node:path';
import assert from 'node:assert/strict';
const root=resolve(import.meta.dirname,'../dist');
const id='turn-process';
const meta={id,name:'Turn process',working_dir:'/fixture',project_hash:'fixture',created_at:1700000000000,updated_at:1700000004000,message_count:4};
const png='iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/l9sAAAAASUVORK5CYII=';
const full=[
  {role:'user',content:'Compare these [Image #1] [Image #2]',source_seq:2,images:[{media_type:'image/png',data:png},{media_type:'image/png',data:png}]},
  {role:'assistant',content:'Images received'},
  {role:'user',content:'Missing original [Image #1]',source_seq:4,images:[{media_type:'image/png',data:'',missing:true}]},
  {role:'assistant',content:'Original unavailable'},
];
const clients=new Set();
const snapshot=()=>({type:'snapshot',session_id:id,session_name:meta.name,project_hash:'fixture',working_dir:'/fixture',provider:'fixture',model:'fixture',mode:'build',messages:full});
const server=createServer(async(req,res)=>{
  const path=new URL(req.url,'http://localhost').pathname.replace(/^\/(api|webui)\//,'/');
  const json=data=>{res.setHeader('Content-Type','application/json');res.end(JSON.stringify(data));};
  if(path==='/live'){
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
  await page.addInitScript(()=>{localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
  await page.goto(`http://127.0.0.1:${server.address().port}/?sync=1&session=${id}`);
  await page.getByText('Images received',{exact:true}).waitFor();
  const bubbles=page.locator('.user-message-bubble');
  assert.equal((await bubbles.first().innerText()).trim(),'Compare these');
  assert.match(await bubbles.last().innerText(),/\[Image #1\]/);
  assert.equal(await page.locator('.msg-image-button').count(),2);
  const first=page.getByRole('button',{name:'Enlarge image 1',exact:true});
  await first.click();
  const modal=page.locator('dialog.message-image-preview[open]');
  await modal.waitFor();
  assert.equal(await modal.locator('img').evaluate(image=>image.complete&&image.naturalWidth>0),true);
  await page.keyboard.press('Escape'); await modal.waitFor({state:'detached'});
  assert.equal(await first.evaluate(button=>document.activeElement===button),true);
  await page.getByRole('button',{name:'Enlarge image 2',exact:true}).click();
  await modal.waitFor(); await page.getByRole('button',{name:'Close image preview',exact:true}).click();
  await modal.waitFor({state:'detached'});
  await first.click(); await modal.waitFor(); await modal.click({position:{x:4,y:4}});
  await modal.waitFor({state:'detached'});
  await page.setViewportSize({width:390,height:844});
  await first.click(); await modal.waitFor();
  assert.ok((await modal.boundingBox()).width<=391);
  await page.keyboard.press('Escape'); await modal.waitFor({state:'detached'});
  await page.reload(); await first.waitFor();
  assert.equal((await page.locator('.user-message-bubble').first().innerText()).trim(),'Compare these');
  for (const sync of [true, false]) {
    const endpoint=sync?'/live/message':'/chat';
    const submissions=[];
    await page.route(`**${endpoint}`, async route=>{
      const request=route.request();
      submissions.push({bytes:Buffer.byteLength(request.postData()),body:request.postDataJSON()});
      if(submissions.length===1){
        await route.fulfill({status:413,body:'Failed to buffer the request body: length limit exceeded'});
      }else if(submissions.length===2){
        const message="Image input rejected: VL 'test': HTTP 403";
        if(sync) await route.fulfill({json:{accepted:false,error:message}});
        else await route.fulfill({contentType:'text/event-stream',body:'data: '+JSON.stringify({type:'error',message})+'\n\n'});
      }else if(sync){
        await route.fulfill({json:{accepted:true}});
      }else{
        await route.fulfill({contentType:'text/event-stream',body:'data: {"type":"stopped"}\n\n'});
      }
    });
    if(!sync){
      await page.goto(`http://127.0.0.1:${server.address().port}/?sync=0&session=${id}`);
      await first.waitFor();
    }
    const composer=page.locator('.message-input');
    await composer.fill('Describe this image');
    await composer.evaluate((input,{data,size})=>{
      const clipboardData=new DataTransfer();
      const png=Uint8Array.from(atob(data),value=>value.charCodeAt(0));
      clipboardData.items.add(new File([png,new Uint8Array(size-png.length)],'large.png',{type:'image/png'}));
      input.dispatchEvent(new ClipboardEvent('paste',{clipboardData,bubbles:true,cancelable:true}));
    },{data:png,size:1_774_142});
    await page.locator('.input-thumb').waitFor();
    await page.locator('.input-thumb-open').click(); await modal.waitFor();
    assert.equal(await modal.getByRole('button',{name:'Next image',exact:true}).count(),0,'one image has nowhere to step to');
    await page.keyboard.press('Escape'); await modal.waitFor({state:'detached'});
    assert.equal(await composer.inputValue(),'Describe this image','previewing an attachment leaves the draft alone');
    await composer.press('Enter');
    await page.getByRole('alert').filter({hasText:'Compress the images'}).waitFor();
    assert.equal(await composer.inputValue(),'Describe this image');
    assert.equal(await page.locator('.input-thumb').count(),1);
    assert.equal(await bubbles.filter({hasText:'Describe this image'}).count(),0);
    assert.ok(submissions[0].bytes>2*1024*1024);
    assert.equal(submissions[0].body.images[0].data.length,4*Math.ceil(1_774_142/3));
    assert.equal(await page.getByText('length limit exceeded',{exact:false}).count(),0);
    await composer.press('Enter');
    await page.getByRole('alert').filter({hasText:'HTTP 403'}).waitFor();
    assert.equal(await composer.inputValue(),'Describe this image');
    assert.equal(await page.locator('.input-thumb').count(),1);
    assert.equal(await bubbles.filter({hasText:'Describe this image'}).count(),0);
    const retry=page.waitForResponse(response=>response.url().endsWith(endpoint)&&response.ok());
    await composer.press('Enter');
    await retry;
    assert.equal(submissions.length,3);
    assert.deepEqual(submissions[2].body.images,submissions[0].body.images);
    assert.equal(submissions[2].body.message,'Describe this image');
    assert.equal(await page.locator('.input-thumb').count(),0);
  }
  // Several attachments open as one set, and removing one keeps the others.
  await page.evaluate(async()=>{
    const clipboardData=new DataTransfer();
    for(const [index,[w,h]] of [[2400,1600],[300,900],[640,480]].entries()){
      const canvas=Object.assign(document.createElement('canvas'),{width:w,height:h});
      const ink=canvas.getContext('2d');ink.fillStyle=['#d97757','#4a7ebb','#5a9a68'][index];ink.fillRect(0,0,w,h);
      clipboardData.items.add(new File([await new Promise(done=>canvas.toBlob(done))],`${index}.png`,{type:'image/png'}));
    }
    document.querySelector('.message-input').dispatchEvent(new ClipboardEvent('paste',{clipboardData,bubbles:true,cancelable:true}));
  });
  await page.waitForFunction(()=>document.querySelectorAll('.input-thumb').length===3);
  await page.setViewportSize({width:1000,height:700});
  await page.locator('.input-thumb-open').first().click(); await modal.waitFor();
  const count=modal.getByRole('status');
  assert.equal(await count.innerText(),'1 / 3');
  assert.equal(await modal.getByRole('button',{name:'Previous image',exact:true}).isDisabled(),true);
  const picture=modal.locator('img');
  await modal.locator('img.is-zoomable').waitFor();
  const fitted=(await picture.boundingBox()).width;
  await picture.click();
  assert.ok((await picture.boundingBox()).width>fitted*1.5,'a click shows the picture at its own size');
  const stage=modal.locator('.message-image-stage');
  assert.ok(await stage.evaluate(view=>view.scrollLeft>0&&view.scrollTop>0),'zooming keeps the clicked spot in view');
  const scrolled=await stage.evaluate(view=>view.scrollLeft);
  await page.keyboard.press('ArrowRight');
  await page.waitForFunction(from=>document.querySelector('.message-image-stage').scrollLeft>from,scrolled);
  assert.equal(await count.innerText(),'1 / 3','zoomed in, the arrows move the picture');
  await picture.click({position:{x:400,y:300}});
  assert.equal(Math.round((await picture.boundingBox()).width),Math.round(fitted));
  await page.keyboard.press('ArrowRight'); assert.equal(await count.innerText(),'2 / 3');
  await modal.getByRole('button',{name:'Next image',exact:true}).click(); assert.equal(await count.innerText(),'3 / 3');
  await page.keyboard.press('ArrowRight'); assert.equal(await count.innerText(),'3 / 3','stepping stops at the last image');
  await page.keyboard.press('ArrowLeft'); assert.equal(await count.innerText(),'2 / 3','the arrows still work at the end');
  await page.keyboard.press('ArrowRight');
  assert.match(await modal.getByRole('link',{name:'Download',exact:true}).getAttribute('download'),/^image-3\.\w+$/);
  if(process.env.IMAGES_SHOT) await page.screenshot({path:process.env.IMAGES_SHOT});
  await page.keyboard.press('Escape'); await modal.waitFor({state:'detached'});
  if(process.env.IMAGES_SHOT) await page.screenshot({path:process.env.IMAGES_SHOT.replace('.png','-composer.png')});
  await page.locator('.input-thumb-remove').nth(1).click();
  assert.equal(await page.locator('.input-thumb').count(),2);
  // A picture dropped anywhere joins the draft, and the page stays where it is.
  const prevented=await page.evaluate(async()=>{
    const dataTransfer=new DataTransfer();
    const canvas=Object.assign(document.createElement('canvas'),{width:40,height:40});
    dataTransfer.items.add(new File([await new Promise(done=>canvas.toBlob(done))],'drop.png',{type:'image/png'}));
    const send=type=>!document.querySelector('.messages-container').dispatchEvent(new DragEvent(type,{dataTransfer,bubbles:true,cancelable:true}));
    const over=send('dragover');await new Promise(requestAnimationFrame);
    const marked=!!document.querySelector('.input-box.is-drop-target');
    return [over,marked,send('drop')];
  });
  assert.deepEqual(prevented,[true,true,true]);
  await page.waitForFunction(()=>document.querySelectorAll('.input-thumb').length===3);
  assert.equal(await page.locator('.input-box.is-drop-target').count(),0);
  // Start with the host offline. A refresh must not mount an empty app or
  // require a new link when the original pairing is still available.
  const paired = await browser.newPage();
  await paired.addInitScript(()=>{localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
  paired.on('pageerror', error => errors.push(error.message));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const fragment = '#relay=fixture-route-0001&token=fixture-token-0001';
  const link = origin + '/webui/?sync=1' + fragment;
  // A paired refresh must not offer re-pairing while the first probe is pending.
  const refresh = await browser.newPage({viewport:{width:1200,height:900}});
  const reads = new Map();
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  await refresh.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname;
    const count = (reads.get(path) || 0) + 1;
    reads.set(path, count);
    if (path === '/api/project') await gate;
    if (count === 1 && ['/api/projects','/api/projects/fixture/sessions','/api/chat/active'].includes(path)) {
      return route.fulfill({status:503,json:{}});
    }
    if (path === '/api/projects') return route.fulfill({json:[
      {hash:'fixture', name:'Fixture', working_dir:'/fixture',session_count:1,created_at:0,last_updated:0},
    ]});
    return route.continue();
  });
  await refresh.goto(origin + '/webui/?session=' + id + fragment);
  await refresh.locator('.auth-required[role=status]').waitFor({timeout:3000});
  assert.equal(await refresh.locator('.relay-pair').count(), 0);
  release();
  await refresh.getByText('Images received',{exact:true}).waitFor({timeout:5000});
  await refresh.locator('.sidebar-project-sessions .session-item').first().waitFor({timeout:5000});
  await refresh.locator('.message-input').fill('draft');
  await refresh.locator('.btn-send:enabled').waitFor({timeout:5000});
  assert.equal(reads.get('/api/chat/active'), 2);
  assert.equal(reads.get('/api/project'), 1);
  assert.equal(await refresh.locator('.sidebar-project-retry,.chat-recovery-status,.btn-stop').count(), 0);
  // Keep an older URL lookup in flight while the user explicitly picks the fixture.
  let finishLookup;
  const pendingLookup = new Promise(resolve => { finishLookup = resolve; });
  await refresh.route('**/api/sessions/resolve/old', async route => {
    await pendingLookup;
    await route.fulfill({json:{...meta,id:'old',name:'Old session'}});
  });
  const started = refresh.waitForRequest('**/api/sessions/resolve/old');
  await refresh.goto(origin + '/webui/?session=old');
  await started;
  await refresh.locator('.sidebar-project-sessions .session-item').first().click();
  await refresh.getByText('Images received',{exact:true}).waitFor({timeout:5000});
  const completed = refresh.waitForResponse('**/api/sessions/resolve/old');
  finishLookup();
  await (await completed).finished();
  await refresh.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(new URL(refresh.url()).searchParams.get('session'), id.slice(0,8));
  await refresh.close();

  // A longer discovery outage must not appear as a running operation or lose a draft.
  const interrupted = await browser.newPage({viewport:{width:390,height:840}});
  interrupted.setDefaultTimeout(10000);
  let unavailable = true, probes = 0, posts = 0;
  interrupted.on('request', req => {
    if (['/api/chat','/api/live/message'].includes(new URL(req.url()).pathname)) posts++;
  });
  await interrupted.route('**/api/chat/active', route => {
    probes++;
    return unavailable ? route.fulfill({status:503,json:{}}) : route.continue();
  });
  await interrupted.goto(origin + '/webui/?session=' + id + fragment);
  await interrupted.getByText('Images received',{exact:true}).waitFor();
  const draftBox = interrupted.locator('.message-input');
  await draftBox.fill('not submitted');
  const height = await interrupted.locator('.input-box').evaluate(el=>el.offsetHeight);
  await interrupted.locator('.connection-status').waitFor();
  assert(probes >= 3);
  assert.equal(await interrupted.locator('.btn-stop,.chat-recovery-status').count(),0);
  assert.equal(await interrupted.locator('.btn-send').isDisabled(),true);
  assert.equal(await interrupted.locator('.input-box').evaluate(el=>el.offsetHeight),height);
  await draftBox.blur();
  await interrupted.locator('.connection-status').waitFor();
  assert.equal(await interrupted.locator('.connection-status').evaluate(el=>el.getBoundingClientRect().right <= innerWidth),true);
  await draftBox.focus();
  unavailable = false;
  await interrupted.evaluate(()=>window.dispatchEvent(new Event('online')));
  await interrupted.locator('.btn-send:enabled').waitFor();
  assert.equal(await interrupted.locator('.connection-status').count(),0);
  assert.equal(await draftBox.inputValue(),'not submitted');
  assert.equal(posts,0);
  await interrupted.close();
  let status = 503;
  await paired.route('**/api/project', route => status === 200
    ? route.continue() : route.fulfill({status, json:{}}));
  await paired.goto(link);
  await paired.locator('.auth-required[role=status]').waitFor();
  assert.equal(await paired.locator('.auth-required-card').count(), 0);
  await paired.locator('.auth-required-card [role=status]').waitFor();
  assert.equal(await paired.locator('.relay-pair').count(), 0);
  assert.equal(new URL(paired.url()).hash, '');
  await paired.getByRole('button',{name:'Has the sharing link changed?'}).click();
  await paired.locator('.relay-pair input').waitFor();
  await paired.reload();
  await paired.locator('.auth-required-card [role=status]').waitFor();
  assert.equal(await paired.locator('.relay-pair').count(), 0);
  assert.equal(await paired.locator('.message-input').count(), 0);
  status = 200;
  await paired.locator('.message-input').waitFor({timeout:12000});
  await paired.evaluate(() => sessionStorage.removeItem('atomcode.webuiRelay.v1'));
  await paired.reload();
  const field = paired.locator('.relay-pair input');
  await field.fill(link.replace('127.0.0.1', 'example.com'));
  await field.press('Enter');
  await paired.locator('.relay-pair [role=alert]').waitFor();
  await field.fill(link);
  await field.press('Enter');
  await paired.locator('.message-input').waitFor();
  status = 401;
  await paired.reload();
  await field.waitFor();
  status = 200;
  await paired.evaluate(hash => { location.hash = hash; }, fragment.replace('0001', '0002'));
  await paired.waitForFunction(() => JSON.parse(sessionStorage.getItem('atomcode.webuiRelay.v1')).route.endsWith('0002'));
  await paired.locator('.message-input').waitFor();
  assert.equal(new URL(paired.url()).hash, '');
  // Re-pairing to the same route and session recovers the composer. A new
  // route with the same session id must not inherit it without user action.
  await paired.getByText('Images received',{exact:true}).waitFor();
  const draft = paired.locator('.message-input');
  await draft.fill('draft before pairing');
  await draft.evaluate((el,data)=>{
    const dt=new DataTransfer();
    dt.items.add(new File([Uint8Array.from(atob(data),c=>c.charCodeAt(0))],'screen.png',{type:'image/png'}));
    el.dispatchEvent(new ClipboardEvent('paste',{clipboardData:dt,bubbles:true,cancelable:true}));
  },png);
  await paired.locator('.input-thumb').waitFor();
  for (const route of ['0002','0003']) {
    status=401;
    await paired.evaluate(()=>window.dispatchEvent(new Event('online')));
    await field.waitFor();
    status=200;
    await field.fill(link.replace('route-0001','route-'+route).replace('token-0001','token-'+route));
    await Promise.all([paired.waitForEvent('load'),field.press('Enter')]);
    await paired.getByText('Images received',{exact:true}).waitFor();
    if (route==='0003') {
      await paired.getByRole('button',{name:'Restore draft'}).waitFor();
      assert.equal(await draft.inputValue(),'');
      assert.equal(await paired.locator('.input-thumb').count(),0);
      await paired.getByRole('button',{name:'Restore draft'}).click();
    }
    await paired.locator('.input-thumb').waitFor();
    assert.equal(await draft.inputValue(),'draft before pairing');
    assert.equal(await paired.evaluate(()=>sessionStorage.getItem('atomcode.relayDraft.v1')),null);
  }
  await paired.close();
  console.log('PASS: relay startup retry, lost pairing and same-tab link replacement');

  // Only the explicit relay rejection proves a message never reached
  // AtomCode. Cover both live submit and standalone chat without real secrets.
  for (const [sync, code] of [[true,'daemon_offline'],[false,'daemon_offline'],[true,'daemon_busy'],[false,'daemon_busy'],[true,'gateway'],[false,'gateway']]) {
    const remote=await browser.newPage();
    remote.on('pageerror',error=>errors.push(error.message));
    await remote.addInitScript(()=>{localStorage.setItem('atomcode.lang','en');localStorage.setItem('atomcode.onboarding.done','1');});
    const submissions=[];
    const endpoint=sync?'/api/live/message':'/api/chat';
    await remote.route('**'+endpoint,async route=>{
      submissions.push(route.request().postDataJSON());
      if(submissions.length===1) {
        if(code==='gateway') await route.fulfill({status:502,body:'Bad gateway'});
        else await route.fulfill({status:503,json:{error:{code,message:'not forwarded'}}});
      } else if(sync) {
        await route.fulfill({json:{accepted:true}});
      } else {
        await route.fulfill({contentType:'text/event-stream',body:'data: {"type":"stopped"}\n\n'});
      }
    });
    await remote.goto(`http://127.0.0.1:${server.address().port}/webui/?sync=${Number(sync)}&session=${id}#relay=fixture-route-0001&token=fixture-token-0001`);
    await remote.getByText('Images received',{exact:true}).waitFor();
    const box=remote.locator('.message-input');
    await box.fill('keep this draft');
    await box.evaluate((input,data)=>{
      const clipboardData=new DataTransfer();
      clipboardData.items.add(new File([Uint8Array.from(atob(data),c=>c.charCodeAt(0))],'test.png',{type:'image/png'}));
      input.dispatchEvent(new ClipboardEvent('paste',{clipboardData,bubbles:true,cancelable:true}));
    },png);
    await remote.locator('.input-thumb').waitFor();
    await box.press('Enter');
    await remote.getByRole('alert').filter({hasText:code==='gateway'?'Delivery unknown':'Message not delivered'}).waitFor();
    if(code === 'daemon_busy') await remote.getByText(/Relay busy/).waitFor();
    if(sync) await remote.locator('.btn-send:enabled').waitFor();
    assert.equal(await box.inputValue(),'keep this draft');
    assert.equal(await remote.locator('.input-thumb').count(),1);
    assert.equal(submissions.length,1);
    // Ambiguous delivery never authorizes an automatic retry. Standalone
    // chat keeps its existing operation lock until explicitly reconciled.
    if(code==='gateway') {
      await remote.waitForTimeout(400);
      assert.equal(submissions.length,1);
      await remote.close();
      continue;
    }
    const sent=remote.waitForResponse(response=>response.url().endsWith(endpoint)&&response.ok());
    await box.press('Enter');
    await sent;
    assert.equal(submissions.length,2);
    assert.deepEqual(submissions[1].images,submissions[0].images);
    assert.equal(submissions[1].message,'keep this draft');
    await remote.close();
  }
  console.log('PASS: relay offline and busy draft restoration and manual resend');
  assert.deepEqual(errors,[]);
  console.log('PASS: image previews, large clipboard upload, localized 413, rejected vision input and draft retry');
} finally {
  for(const client of clients)client.end(); await browser.close(); server.closeAllConnections(); server.close();
}
