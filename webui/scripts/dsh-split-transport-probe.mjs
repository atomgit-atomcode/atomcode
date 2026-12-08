// Standalone browser experiment. It has no connection to an AtomCode daemon.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { setTimeout as delay } from 'node:timers/promises';
import { chromium } from 'playwright';

const route = '/split-fixture';
const grants = new Set();
const deliveries = [];
let pane;
let replyDelay = 0;
const server = createServer(async (request,response) => {
  if (request.method === 'GET' && request.url === '/') {
    response.writeHead(200,{'content-type':'text/html'}).end('<title>Split transport probe</title>');
    return;
  }
  if (request.url !== route || request.method !== 'POST' || request.headers.origin !== 'null') {
    response.writeHead(404).end();
    return;
  }
  let grant = '';
  for await (const part of request) grant += part;
  const accepted = grants.has(grant);
  const created = accepted && !pane ? randomUUID() : null;
  if (created) pane = created;
  deliveries.push({accepted,created});
  if (replyDelay) await delay(replyDelay);
  response.writeHead(accepted ? 200 : 403,{'Access-Control-Allow-Origin':'null','Cache-Control':'no-store'}).end(created ?? '');
});
server.listen(0,'127.0.0.1');
await once(server,'listening');
const origin = 'http://127.0.0.1:'+server.address().port;
let browser;
try {
  browser = await chromium.launch({executablePath:process.env.DSH_BROWSER || (process.platform === 'darwin'
    ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath())});
  const page = await browser.newPage();
  await page.goto(origin);
  await page.evaluate(() => {
    let reserved = false;
    window.addEventListener('message',e => {
      if (e.origin !== 'null' || e.data !== 'request-split' || !e.ports[0]) return;
      const won = !reserved;
      reserved = true;
      e.ports[0].postMessage(won);
    });
  });
  async function addFrame(name,allowFixture) {
    await page.evaluate(({name,allowed}) => {
      const frame = document.createElement('iframe');
      frame.name = name;
      frame.sandbox = 'allow-scripts';
      frame.srcdoc = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'unsafe-inline\';'+
        (allowed ? 'connect-src '+allowed+';' : '')+'"><title>Plugin fixture</title>';
      document.body.append(frame);
    },{name,allowed:allowFixture && origin+route});
    const locator = page.frameLocator('iframe[name="'+name+'"]');
    await locator.locator('title').waitFor({state:'attached'});
    return page.frame({name});
  }
  const clients = [await addFrame('a',false),await addFrame('b',false)];
  // Both listeners start from the same valid one-pane snapshot. Host answers are serialized.
  const results = await Promise.all(clients.map(client => client.evaluate(async () => {
    const channel = new MessageChannel();
    let observed;
    const reply = new Promise(resolve => { channel.port1.onmessage = event => { observed=event.data; resolve(observed); }; });
    parent.postMessage('request-split','*',[channel.port2]);
    const synchronous = observed ?? null;
    const confirmed = await reply;
    channel.port1.close();
    return {synchronous,confirmed};
  })));
  assert.deepEqual(results.map(r => r.synchronous),[null,null]);
  assert.deepEqual(results.map(r => r.confirmed).sort(),[false,true]);
  // No optimistic ID can be confirmed on the plugin's calling stack by this bridge.
  async function call(client,grant) {
    return client.evaluate(({url,grant}) => {
      const xhr = new XMLHttpRequest();
      xhr.open('POST',url,false);
      let timeoutError;
      try { xhr.timeout=500; } catch (error) { timeoutError=error.name; }
      let ticked = false;
      setTimeout(() => { ticked = true; },0);
      const start = performance.now();
      try {
        xhr.send(grant);
        return {status:xhr.status,id:xhr.responseText || null,timeoutError,ticked,elapsed:performance.now()-start};
      } catch (error) { return {error:error.name,timeoutError}; }
    },{url:origin+route,grant});
  }
  const first = randomUUID(), second = randomUUID();
  grants.add(first); grants.add(second);
  assert.equal((await call(clients[0],first)).error,'NetworkError');
  assert.equal(deliveries.length,0);
  const scoped = [await addFrame('c',true),await addFrame('d',true)];
  const responses = await Promise.all(scoped.map((client,i) => call(client,[first,second][i])));
  assert.ok(responses.every(result => result.status === 200 && result.timeoutError === 'InvalidAccessError'));
  assert.deepEqual(responses.map(r => r.id).filter(Boolean),[pane]);
  assert.equal(typeof pane,'string');
  pane = undefined;
  grants.delete(first);
  assert.equal((await call(scoped[0],first)).status,403);
  assert.equal(pane,undefined);
  replyDelay = 220;
  const delayed = await call(scoped[1],second);
  assert.equal(delayed.id,pane);
  assert.equal(delayed.ticked,false);
  assert.ok(delayed.elapsed >= 200,`Delayed call returned after ${delayed.elapsed}ms`);
  assert.equal(typeof pane,'string');
  console.log('Opaque frames: posted replies are asynchronous; current CSP blocks the fixture request. A scoped synchronous request admits one split, rejects a revoked grant, and disallows a client timeout. A delayed reply blocks the calling frame’s timer until the call returns.');
} finally {
  await browser?.close();
  server.close();
}
