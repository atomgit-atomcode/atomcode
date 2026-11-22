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
