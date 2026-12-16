// A host-admitted request stays open until every response frame is acknowledged.
// One cancelled stdio request aborts its HTTP handler and pending callbacks.
import {randomUUID} from 'node:crypto'

const origin = 'http://plugin.invalid'
const requestHeaders = new Set(['accept','accept-language','content-type','range','if-range','if-match','if-none-match','if-modified-since','if-unmodified-since'])
const responseHeaders = new Set(['content-type','content-length','content-range','accept-ranges','etag','last-modified','cache-control','allow'])

export async function exchange(ctx, dispatch, params, signal, callback) {
  const {path, method, headers, body, exchangeId, packageName} = params
  if (typeof exchangeId !== 'string' || !exchangeId || typeof path !== 'string' ||
      !path.startsWith('/') || path.startsWith('//') || /[\\#\u0000-\u0020]/u.test(path)) throw Error('Invalid plugin request target')
  const url = new URL(path,origin)
  if (url.origin !== origin || !['GET','HEAD','POST','PUT','PATCH','DELETE','OPTIONS'].includes(method)) throw Error('Invalid plugin request')
  const input = new Headers(headers)
  for (const name of input.keys()) if (!requestHeaders.has(name)) throw Error('Unsupported plugin request header: ' + name)
  if (body != null && (typeof body !== 'string' || body.length > 16 * 1024 * 1024)) throw Error('Invalid plugin request body')
  const bytes = body == null ? undefined : Buffer.from(body,'base64')
  if (bytes && bytes.toString('base64') !== body) throw Error('Invalid plugin request encoding')
  const lifetime = new AbortController()
  const stopped = AbortSignal.any([lifetime.signal,signal])
  const req = new Request(url,{method,headers:input,body:bytes,signal:stopped})
  const fiber = ctx.plugin({apply(owner) { owner.effect(() => () => lifetime.abort()) }})
  const send = frame => callback('browser/response',{exchangeId,...frame},stopped)
  try {
    await fiber.await()
    stopped.throwIfAborted()
    const peer = {id:randomUUID(),ctx:fiber.ctx,signal:stopped,principal:{kind:'owner'},interactions:'none',dispose:() => fiber.dispose()}
    const result = await dispatch(packageName,req,peer)
    const permitted = Array.from(result.headers).filter(([name]) => responseHeaders.has(name))
    await send({status:result.status,headers:permitted})
    if (result.body) {
      for await (const chunk of result.body) {
        for (let i=0; i<chunk.length; i+=49152) {
          await send({data:Buffer.from(chunk.subarray(i,i+49152)).toString('base64')})
        }
      }
    }
    return null
  } finally {
    lifetime.abort()
    await fiber.dispose()
  }
}
