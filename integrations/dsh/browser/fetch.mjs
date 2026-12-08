// Raw relative fetch is part of the DSH web plugin contract. Only the parent
// knows the authenticated daemon URL and the package revision bound to this frame.
export function installPluginFetch(token) {
  const nativeFetch = globalThis.fetch.bind(globalThis)
  globalThis.fetch = async (input,init) => {
    if (typeof input !== 'string' || !input.startsWith('/') || input.startsWith('//')) return nativeFetch(input,init)
    const request = new Request(new URL(input,'http://plugin.invalid'),init)
    const {signal} = request
    signal.throwIfAborted()
    let body
    if (request.body) {
      const bytes = new Uint8Array(await request.arrayBuffer())
      if (bytes.length > 12 * 1024 * 1024) throw Error('Plugin request too large')
      const parts = []
      for (let i=0; i<bytes.length; i+=32768) parts.push(String.fromCharCode(...bytes.subarray(i,i+32768)))
      body = btoa(parts.join(''))
    }
    signal.throwIfAborted()
    const channel = new MessageChannel()
    const port = channel.port1
    return new Promise((resolve,reject) => {
      let stream
      let pendingPull
      const close = () => { signal.removeEventListener('abort',abort); port.close(); pendingPull?.() }
      function abort() {
        port.postMessage('cancel')
        stream?.error(signal.reason)
        reject(signal.reason)
        close()
      }
      signal.addEventListener('abort',abort,{once:true})
      port.onmessage = ({data}) => {
        if (data.error) {
          const error = Error(data.error)
          stream?.error(error)
          reject(error)
          close()
        } else if (data.done) {
          stream?.close()
          close()
        } else if (typeof data.data === 'string') {
          stream.enqueue(Uint8Array.from(atob(data.data),ch => ch.charCodeAt(0)))
          pendingPull?.()
        } else {
          const hasBody = request.method !== 'HEAD' && ![204,205,304].includes(data.status)
          const responseBody = hasBody ? new ReadableStream({
            start(controller) { stream = controller },
            pull() { return new Promise(next => { pendingPull=next; port.postMessage('pull') }) },
            cancel() { port.postMessage('cancel'); close() },
          }) : null
          resolve(new Response(responseBody,{status:data.status,headers:data.headers}))
        }
      }
      parent.postMessage({type:'atomcode.dsh.fetch',token,path:input,method:request.method,
        headers:[...request.headers],body},'*',[channel.port2])
    })
  }
}
