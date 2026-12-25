import { test } from 'node:test';
import assert from 'node:assert/strict';
import { prepareDevice } from './rememberDevice.ts';

const owner = {route:'a'.repeat(32),token:'b'.repeat(32)};
const grant = {...owner, project:"demo", token:'dev1_' + 'c'.repeat(32),expires:2000000000};

test('old relay and old daemon keep working without device storage', async () => {
  for (const oldRelay of [true,false]) {
    const calls: string[] = [];
    const result = await prepareDevice(owner, async url => {
      calls.push(String(url));
      return oldRelay || url !== '/relay/device' ? new Response(null,{status:404})
        : Response.json({version:1,grant:null});
    });
    assert.deepEqual(result,owner);
    assert.deepEqual(calls,oldRelay ? ['/relay/device'] : ['/relay/device','/api/tunnel/devices']);
  }
});

test('only the delegated credential is saved, restored and reused for the same computer', async () => {
  for (const previous of [null,grant,{...grant,route:'d'.repeat(32)}]) {
    const calls: RequestInit[] = [];
    const result = await prepareDevice(owner, async (url,init) => {
      calls.push(init!);
      if (url === '/api/tunnel/devices') return Response.json(grant);
      return Response.json({version:1,grant:previous});
    });
    assert.deepEqual(result,grant);
    assert.equal(calls[1].credentials,'omit');
    assert.equal(new Headers(calls[1].headers).get('X-AtomCode-Previous-Device'), previous === grant ? grant.token : null);
    if (previous === grant) assert.equal(calls.length,2);
    else assert.deepEqual(JSON.parse(String(calls[2].body)),{action:'save',...grant});
    assert.ok(!JSON.stringify(calls.filter(c=>c.credentials === 'same-origin')).includes(owner.token));
  }
  assert.deepEqual(await prepareDevice(null,async()=>Response.json({version:1,grant})),grant);
  assert.equal(await prepareDevice(null,async()=>Response.json({version:1,grant:owner})),null);
});

test('a bookmark overrides another tab credential, and a missing connection fails closed', async () => {
  const {routeTag} = await import('./rememberDevice.ts');
  const other = {...grant,route:'d'.repeat(32),token:'dev1_'+'e'.repeat(32)};
  const device = await routeTag(other.route);
  let requested;
  const selected = await prepareDevice(grant,async (_,init) => {
    requested = JSON.parse(String(init?.body));
    return Response.json({version:1, grant:other});
  },device);
  assert.deepEqual(requested,{action:'restore',device});
  assert.deepEqual(selected,other);
  assert.equal(await prepareDevice(grant,async()=>Response.json({version:1,grant}),device),null);
  const choices = [{device,project:'A'}, {device:await routeTag(grant.route),project:'B'}];
  let visible;
  assert.equal(await prepareDevice(null,async()=>Response.json({version:1,grant:null,choices}),
    null, items => { visible = items; }),null);
  assert.deepEqual(visible,choices);
});
