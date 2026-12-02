// Read the attached mirror through DSH's history contract. The private query
// face cannot prepare an archived session or promote one to a running agent.
import {SessionObservationReader} from '../../../packages/session-query/session-query/src/observation.ts'
import {HistoryController} from '../../../packages/api/session-controller/src/history/controller.ts'
import {WebController} from '../../../packages/api/session-controller/src/web/controller.ts'

export function liveSessionHistory(ctx) {
  const local = ctx.isolate('sessionQuery')
  const reader = new SessionObservationReader(local)
  local.provide('sessionQuery',{
    observeSession(id, options) {
      if (!local.sessions.get(id)) throw Error('Shadow history unavailable')
      return reader.read(id,options)
    },
  })
  const history = new HistoryController(local)
  const web = new WebController(local,history,() => { throw Error('Cannot activate a session from history') })
  function check(binding, request, signal) {
    signal.throwIfAborted()
    if (request?.address?.kind !== 'session' || request.address.sessionId !== binding.session.id ||
        local.sessions.get(binding.session.id) !== binding.session) throw Error('Shadow history binding changed')
  }
  async function confirmed(binding,request,signal) {
    signal.throwIfAborted()
    // Session.append publishes synchronously. Rust acknowledges its durable
    // facts asynchronously, so wait for the commits covering the captured cut.
    let stop
    const cancelled = new Promise((_,reject) => {
      stop = () => reject(signal.reason)
      signal.addEventListener('abort',stop,{once:true})
    })
    try { await Promise.race([binding.tail,cancelled]) }
    finally { signal.removeEventListener('abort',stop) }
    check(binding,request,signal)
  }
  return {
    async page(binding,request,signal) {
      check(binding,request,signal)
      const page = await history.events(request,signal)
      await confirmed(binding,request,signal)
      return page
    },
    async *follow(binding,request,signal) {
      check(binding,request,signal)
      for await (const frame of web.follow({...request,activate:false},signal)) {
        await confirmed(binding,request,signal)
        yield frame
      }
    },
  }
}
