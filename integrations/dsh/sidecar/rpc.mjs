// One peer per process generation. Each incoming request owns an AbortSignal;
// pass that signal to reverse requests so cancellation follows only its subtree.
import { createInterface } from 'node:readline'

export function connect(input, output, dispatch) {
  const reader = createInterface({ input, crlfDelay: Infinity })
  const incoming = new Map()
  const outgoing = new Map()
  let sequence = 0
  let closed = false

  function send(fields) {
    if (closed) throw new Error('DSH transport closed')
    output.write(JSON.stringify({ jsonrpc: '2.0', ...fields }) + '\n')
  }

  function request(method, params, signal, { waitForCancellation = false, onProgress } = {}) {
    signal?.throwIfAborted()
    const id = 'js-' + ++sequence
    return new Promise((resolve, reject) => {
      function cancel() {
        if (!outgoing.has(id)) return
        if (!waitForCancellation) settle(signal.reason)
        send({ method: '$/cancelRequest', params: { id } })
      }
      function settle(error, value) {
        signal?.removeEventListener('abort', cancel)
        outgoing.delete(id)
        if (error) reject(error)
        else resolve(value)
      }
      outgoing.set(id, {settle, onProgress, signal})
      signal?.addEventListener('abort', cancel, { once: true })
      try {
        send({ id, method, params })
      } catch (error) {
        settle(error)
      }
    })
  }

  function close() {
    if (closed) return
    closed = true
    const error = new Error('DSH transport closed')
    for (const {settle} of outgoing.values()) settle(error)
    for (const controller of incoming.values()) controller.abort(error)
    reader.close()
  }

  async function receive(line) {
    const message = JSON.parse(line)
    if (message.jsonrpc !== '2.0') throw new Error('Invalid JSON-RPC version')
    const { id, method, params } = message
    if (method === '$/cancelRequest') {
      incoming.get(params.id)?.abort()
      return
    }
    if (method === '$/progress' && id === undefined) {
      const call = outgoing.get(params.id)
      if (call && !call.signal?.aborted) call.onProgress?.(params.value)
      return
    }
    if (method === undefined) {
      outgoing.get(id)?.settle(message.error && new Error(message.error.message), message.result)
      return
    }
    if (id === undefined || incoming.has(id)) throw new Error('Invalid DSH request id')
    const controller = new AbortController()
    incoming.set(id, controller)
    try {
      const result = await dispatch(method, params, controller.signal, request)
      controller.signal.throwIfAborted()
      if (!closed) send({ id, result: result ?? null })
    } catch (error) {
      if (!closed) send({ id, error: {
        code: controller.signal.aborted ? -32800 : -32000,
        message: String(error.message ?? error),
      } })
    } finally {
      incoming.delete(id)
    }
  }

  reader.on('line', line => { receive(line).catch(close) })
  reader.once('close', close)
  input.once('error', close)
  output.once('error', close)
  return { request, close }
}
