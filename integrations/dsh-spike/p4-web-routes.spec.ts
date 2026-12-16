// Contract for the browser-to-plugin route bridge. Exercise unmodified DSH dispatch.
import { Context } from '@deepseek-ai/cordis'
import type { PeerScope } from '@deepseek-ai/dsh-typert-protocol'
import WebServer from '@deepseek-ai/dsh-host-webserver'
import { expect, it, onTestFinished } from 'vitest'

it('keeps identical handler routes separate and delivers cancellation to a streaming handler', async () => {
  const root = new Context()
  onTestFinished(() => root.fiber.dispose())
  const closed = Promise.withResolvers<void>()
  const origins: string[] = []
  for (const label of ['first', 'second']) {
    const ctx = root.isolate('webServer')
    await ctx.plugin(WebServer, { host: '127.0.0.1', port: 0 }).await()
    const origin = ctx.webServer.getOrigin()
    origins.push(origin)
    const lifetime = new AbortController()
    const peer: PeerScope = {
      id:label as PeerScope['id'],ctx,principal:{kind:'owner'},interactions:'none',
      signal:lifetime.signal,async dispose() { lifetime.abort() },
    }
    // rc.3 supports route auth; rc.5 leaves it to the handler.
    const access = {auth:'anonymous' as const}
    ctx.effect(() => ctx.webServer.register({
      ...access, path:'/plugin', kind:'prefix',
      handler(req, res) {
        if (req.headers['x-probe-owner'] !== label) {
          res.writeHead(403)
          res.end()
          return
        }
        if (req.url === '/plugin/stream') {
          res.once('close', () => closed.resolve())
          res.writeHead(200, {'content-type':'text/event-stream'})
          res.write('data: ready\n\n')
        } else {
          res.end(label + ' ' + req.method)
        }
      },
    }))
    const request = new Request(origin + '/plugin')
    // readResource deliberately does not dispatch IncomingMessage handlers.
    expect((await ctx.webServer.readResource(request, peer)).status).toBe(404)
    expect((await fetch(request)).status).toBe(403)
    const response = await fetch(request, {method:'POST',headers:{'x-probe-owner':label}})
    expect(await response.text()).toBe(label + ' POST')
  }
  expect((await fetch(origins[1] + '/plugin', {headers:{'x-probe-owner':'first'}})).status).toBe(403)
  const cancel = new AbortController()
  try {
    const stream = await fetch(origins[0] + '/plugin/stream', {headers:{'x-probe-owner':'first'}, signal:cancel.signal})
    expect(stream.headers.get('content-type')).toBe('text/event-stream')
    const reader = stream.body!.getReader()
    const decoder = new TextDecoder()
    let event = ''
    while (!event.includes('\n\n')) {
      const chunk = await reader.read()
      if (chunk.done) break
      event += decoder.decode(chunk.value, {stream:true})
    }
    expect(event).toBe('data: ready\n\n')
  } finally {
    cancel.abort()
  }
  await closed.promise
  const other = await fetch(origins[1] + '/plugin', {headers:{'x-probe-owner':'second'}})
  expect(await other.text()).toBe('second GET')
})
