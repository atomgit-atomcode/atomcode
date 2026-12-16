import assert from 'node:assert/strict'
import test from 'node:test'
import { PassThrough } from 'node:stream'
import { connect } from './rpc.mjs'

test('cancelling A during a reverse request leaves B and the channel live', async () => {
  const forward = new PassThrough()
  const reverse = new PassThrough()
  const entered = Promise.withResolvers()
  const cancelled = Promise.withResolvers()
  const releaseB = Promise.withResolvers()
  const host = connect(reverse, forward, async (method, _, signal) => {
    assert.equal(method, 'reverse')
    entered.resolve()
    await new Promise(resolve => signal.addEventListener('abort', resolve, { once: true }))
    cancelled.resolve()
    signal.throwIfAborted()
  })
  const child = connect(forward, reverse, async (method, value, signal, request) => {
    if (method === 'A') return request('reverse', {}, signal)
    if (method === 'B') await releaseB.promise
    return value
  })
  try {
    const controller = new AbortController()
    const a = host.request('A', {}, controller.signal)
    const b = host.request('B', 'second')
    await entered.promise
    controller.abort()
    await assert.rejects(a, { name: 'AbortError' })
    await cancelled.promise
    releaseB.resolve()
    assert.equal(await b, 'second')
    assert.equal(await host.request('echo', 'still live'), 'still live')
  } finally {
    host.close()
    child.close()
  }
})

test('a caller can await host cleanup after sending request cancellation', async () => {
  const forward = new PassThrough()
  const reverse = new PassThrough()
  const entered = Promise.withResolvers()
  const cancelling = Promise.withResolvers()
  const release = Promise.withResolvers()
  const host = connect(reverse, forward, () => {})
  const peer = connect(forward, reverse, async (method, _, signal) => {
    if (method === 'ping') return 'live'
    entered.resolve()
    await new Promise(resolve => signal.addEventListener('abort', resolve, {once:true}))
    cancelling.resolve()
    await release.promise
  })
  try {
    const stop = new AbortController()
    let settled = false
    const result = host.request('run',{},stop.signal,{waitForCancellation:true})
      .catch(() => { settled = true })
    await entered.promise
    stop.abort()
    await cancelling.promise
    assert.equal(await host.request('ping',{}),'live')
    assert.equal(settled,false)
    release.resolve()
    await result
    assert.equal(settled,true)
  } finally { peer.close(); host.close() }
})

test('progress belongs to a live request and stops immediately on cancellation', async () => {
  const incoming = new PassThrough()
  const outgoing = new PassThrough()
  const frames = []
  outgoing.on('data', bytes => frames.push(JSON.parse(bytes)))
  const peer = connect(incoming,outgoing,() => {})
  const send = fields => incoming.write(JSON.stringify({jsonrpc:'2.0',...fields}) + '\n')
  const progress = (id,value) => send({method:'$/progress',params:{id,value}})
  try {
    const stop = new AbortController()
    const seen = []
    const a = peer.request('shell/run',{},stop.signal,{waitForCancellation:true,onProgress:v => seen.push(['A',v])})
    const b = peer.request('shell/run',{},undefined,{onProgress:v => seen.push(['B',v])})
    const [first,second] = frames
    progress(second.id,'first')
    progress(first.id,'second')
    stop.abort()
    progress(first.id,'cancelled')
    send({id:second.id,result:'done'})
    await b
    progress(second.id,'late')
    send({id:first.id,result:'cleaned up'})
    await a
    assert.deepEqual(seen,[['B','first'],['A','second']])
  } finally { peer.close() }
})
