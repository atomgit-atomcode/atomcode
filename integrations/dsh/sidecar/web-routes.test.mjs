import assert from 'node:assert/strict'
import test from 'node:test'
import {packageRoutes} from './web-routes.mjs'

const get = path => new Request('https://plugin.invalid' + path)
const value = value => (_, res) => res.end(value)
const peer = {signal:new AbortController().signal}

test('dispatches only the admitted package; exact and longest segment prefix take precedence', async () => {
  for (const label of ['first','second']) {
    const routes = packageRoutes()
    const add = (kind,path,suffix) => routes.register({kind,path,handler:value(label+suffix)})
    add('prefix','/view','-prefix')
    add('prefix','/view/deep','-deep')
    add('exact','/view/deep/one','-exact')
    assert.equal(await (await routes.dispatch(get('/view/deep/one'),peer)).text(),label+'-exact')
    assert.equal(await (await routes.dispatch(get('/view/deep/two'),peer)).text(),label+'-deep')
    assert.equal(await (await routes.dispatch(get('/view/deeper'),peer)).text(),label+'-prefix')
    assert.equal((await routes.dispatch(get('/viewer'),peer)).status,404)
    assert.equal((await routes.dispatch(get('/view'))).status,401)
  }
})

test('resource routes honor deny, GET/HEAD and lifetime disposal', async () => {
  const routes = packageRoutes()
  const dispose = routes.register({kind:'exact',path:'/asset',auth:({url})=>url.search ? 'deny' : 'anonymous',
    resource:() => new Response('asset',{headers:{etag:'v1'}})})
  assert.equal((await routes.dispatch(get('/asset?restricted'),peer)).status,403)
  const head = await routes.dispatch(new Request(get('/asset'),{method:'HEAD'}))
  assert.equal(head.headers.get('etag'),'v1')
  assert.equal(head.body,null)
  assert.equal((await routes.dispatch(new Request(get('/asset'),{method:'POST'}))).status,405)
  dispose()
  assert.equal((await routes.dispatch(get('/asset'))).status,404)
  routes.register({kind:'exact',path:'/asset',handler:value('replacement')})
  dispose()
  assert.equal(await (await routes.dispatch(get('/asset'),peer)).text(),'replacement')
})

test('unregistering a handler closes its live stream', async () => {
  const routes = packageRoutes()
  const closed = Promise.withResolvers()
  const remove = routes.register({kind:'exact',path:'/events',handler:(_,res) => {
    res.once('close',closed.resolve)
    res.write('first event')
  }})
  const stream = await routes.dispatch(get('/events'),peer)
  const reading = stream.text()
  remove()
  await assert.rejects(reading)
  await closed.promise
})

test('uses the connection API prefix until a plugin supplies its own handler there', async () => {
  const routes = packageRoutes()
  routes.register({kind:'prefix',path:'/api',handler:value('connection')},true)
  routes.register({kind:'prefix',path:'/',handler:value('root')})
  assert.equal(await (await routes.dispatch(get('/other'),peer)).text(),'root')
  const remove = routes.register({kind:'prefix',path:'/api',handler:value('custom')})
  assert.equal(await (await routes.dispatch(get('/api/item'),peer)).text(),'custom')
  remove()
  assert.equal(await (await routes.dispatch(get('/api/item'),peer)).text(),'connection')
})
