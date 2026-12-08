import assert from 'node:assert/strict'
import test from 'node:test'
import {text} from 'node:stream/consumers'
import {dispatchHandler} from './http-handler.mjs'

function call(handler, options = {}, peer) {
  return dispatchHandler(handler, {method:'GET', path:'/plugin', signal:new AbortController().signal, ...options}, peer)
}

test('preserves the HTTP request, peer, status, headers and binary response', async () => {
  const owner = {id:'current peer'}
  const result = await call(async (req, res, peer) => {
    assert.equal(peer, owner)
    assert.equal(req.method, 'POST')
    assert.equal(req.url, '/plugin/action?q=1')
    assert.equal(req.headers.range, 'bytes=1-2')
    assert.equal(await text(req), '调用')
    res.writeHead(206, {'content-range':'bytes 1-2/3'})
    res.end(Buffer.from([0,255]))
  }, {method:'POST',path:'/plugin/action?q=1',headers:{range:'bytes=1-2'},body:Buffer.from('调用')}, owner)
  assert.equal(result.statusCode, 206)
  assert.equal(result.headers['content-range'], 'bytes 1-2/3')
  const chunks = []
  for await (const chunk of result) chunks.push(chunk)
  assert.deepEqual(Buffer.concat(chunks), Buffer.from([0,255]))
})

test('cancelling a streaming response releases its handler while another completes', async () => {
  const stop = new AbortController()
  const closed = Promise.withResolvers()
  const finish = Promise.withResolvers()
  const other = call(async (_, res) => res.end(await finish.promise))
  const response = await call((_, res) => {
    res.once('close',closed.resolve)
    res.writeHead(200, {'content-type':'text/event-stream'})
    res.write('data: ready\n\n')
  }, {signal:stop.signal})
  const reading = text(response)
  stop.abort()
  await assert.rejects(reading)
  await closed.promise
  finish.resolve('still live')
  assert.equal(await text(await other), 'still live')
})

test('a handler exception rejects the request; a pre-cancelled call never enters it', async () => {
  await assert.rejects(call(async () => {throw Error('fixture failed')}), /fixture failed/)
  let entered = false
  await assert.rejects(call(() => {entered = true}, {signal:AbortSignal.abort()}), {name:'AbortError'})
  assert.equal(entered, false)
})

test('a handler that interrupts its response settles the caller', async () => {
  await assert.rejects(call((_, res) => res.destroy()), /interrupted|hang up/)
  const truncated = await call((_, res) => {
    res.write('partial')
    setImmediate(() => res.destroy())
  })
  await assert.rejects(text(truncated))
})

test('the original dsh-pet HTTP helpers accept a POST and serve a byte range', {skip:!process.env.DSH_PET_SOURCE}, async () => {
  const {readFile} = await import('node:fs/promises')
  const {resolve} = await import('node:path')
  const {pathToFileURL} = await import('node:url')
  const file = resolve(process.env.DSH_PET_SOURCE, 'dsh-pet/src/host/http.ts')
  const {readBody,sendFile} = await import(pathToFileURL(file))
  const echo = await call(async (req,res) => res.end(await readBody(req)), {method:'POST',body:'测试'})
  assert.equal(await text(echo),'测试')
  const range = await call((req,res) => sendFile(req,res,file,'application/octet-stream'), {headers:{range:'bytes=1-17'}})
  assert.equal(range.statusCode,206)
  const {buffer} = await import('node:stream/consumers')
  assert.deepEqual(await buffer(range),(await readFile(file)).subarray(1,18))
})
