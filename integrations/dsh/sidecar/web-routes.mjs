// One table per trusted package in one host generation. The parent resolves
// package and session before handing over an admitted peer and a Request.
import {addAbortSignal, Readable} from 'node:stream'
import {dispatchHandler} from './http-handler.mjs'

export function packageRoutes() {
  const exact = new Map()
  const prefixes = new Map()

  const defaults = new Map()

  function register(definition, hostDefault = false) {
    const {kind, path} = definition
    const table = kind === 'exact' ? exact : kind === 'prefix' ? (hostDefault ? defaults : prefixes) : undefined
    if (!table || typeof path !== 'string' || !path.startsWith('/') || table.has(path)) {
      throw Error('Invalid or duplicate plugin route: ' + path)
    }
    const lifetime = new AbortController()
    const route = {...definition, lifetime}
    table.set(path,route)
    return () => {
      if (table.get(path) !== route) return
      table.delete(path)
      lifetime.abort()
    }
  }

  async function dispatch(request, peer) {
    const url = new URL(request.url)
    let route = exact.get(url.pathname)
    let prefix = url.pathname
    while (!route && prefix) {
      route = prefixes.get(prefix) ?? defaults.get(prefix)
      if (prefix === '/') break
      prefix = prefix.slice(0, prefix.lastIndexOf('/')) || '/'
    }
    if (!route) return new Response(null, {status:404})
    const signal = AbortSignal.any([request.signal, route.lifetime.signal, ...(peer ? [peer.signal] : [])])
    signal.throwIfAborted()
    const auth = typeof route.auth === 'function'
      ? route.auth({headers:request.headers, method:request.method, url, transport:'http', signal})
      : route.auth ?? 'required'
    if (auth !== 'anonymous' && (auth !== 'required' || !peer)) {
      return new Response(null, {status:auth === 'required' ? 401 : 403})
    }
    if (route.resource) {
      if (!['GET','HEAD'].includes(request.method)) return new Response(null,{status:405,headers:{allow:'GET, HEAD'}})
      const result = await route.resource(new Request(request,{signal}), peer)
      if (request.method !== 'HEAD') {
        if (result.body) addAbortSignal(signal,result.body)
        return result
      }
      await result.body?.cancel()
      return new Response(null,result)
    }
    const body = request.body && Buffer.from(await request.arrayBuffer())
    const reply = await dispatchHandler(route.handler,{
      method:request.method, path:url.pathname + url.search,
      headers:Object.fromEntries(request.headers), body, signal,
    }, peer)
    const headers = new Headers()
    for (let i=0; i<reply.rawHeaders.length; i+=2) headers.append(reply.rawHeaders[i],reply.rawHeaders[i+1])
    if (request.method === 'HEAD' || [204,205,304].includes(reply.statusCode)) {
      reply.resume()
      return new Response(null,{status:reply.statusCode, headers})
    }
    return new Response(Readable.toWeb(reply), {status:reply.statusCode, headers})
  }
  return {register,dispatch}
}
