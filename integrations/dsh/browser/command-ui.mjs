// The parent serves history only to the lifetime of a user-selected command.
import {ClientSessions} from 'dsh-client-sessions'
import {InputTriggerService} from '@deepseek-ai/dsh-client-ui-input-trigger/client'
import * as commands from '@deepseek-ai/dsh-client-ui-commands/client'

async function* history(token,session,operation,request,signal) {
  signal.throwIfAborted()
  if (request.address?.kind !== 'session' || request.address.sessionId !== session) throw Error('Command session changed')
  const {port1,port2} = new MessageChannel()
  let next = Promise.withResolvers()
  const abort = () => next.resolve({error:'Command cancelled'})
  signal.addEventListener('abort',abort,{once:true})
  port1.onmessage = ({data}) => next.resolve(data)
  const {turnWindow,maxMessages,beforeSeq,throughSeq} = request
  try {
    parent.postMessage({type:'atomcode.dsh.command-history',token,session,operation,turnWindow,maxMessages,beforeSeq,throughSeq},'*',[port2])
    for (;;) {
      port1.postMessage('pull')
      const row = await next.promise
      next = Promise.withResolvers()
      signal.throwIfAborted()
      if (row.error) throw Error(row.error)
      if (row.data !== undefined) yield row.data
      if (row.done) return
    }
  } finally {
    port1.postMessage('cancel')
    port1.close()
    signal.removeEventListener('abort',abort)
  }
}

export async function installCommandUi(ctx,mount) {
  const {session,token,commandSurface} = mount.dataset
  ctx = ctx.isolate('sessions').isolate('inputTriggers')
  const remote = ctx.remote
  function query(operation,request,signal) {
    if (!commandSurface || commandSurface === '$resident') throw Error('Session history requires a dedicated command view')
    return history(token,session,operation,request,signal)
  }
  const sessions = new ClientSessions(ctx,{
    $stream:options => remote.$stream(options),
    session:{
      follow:(request,signal) => query('follow',request,signal),
      async page(request,signal) {
        for await (const page of query('page',request,signal)) return {ok:true,value:page}
        throw Error('Missing session page')
      },
    },
  })
  await ctx.plugin(InputTriggerService).await()
  if (commandSurface) await ctx.plugin(commands).await()
  else await ctx.plugin(commands.CommandUiRuntime).await()
  const command = ctx.commandUi
  // These registries are owned by the pinned CommandUiRuntime. Read them at
  // discovery and dispatch so disposed decorations cannot claim a command.
  const names = () => [...command.live.decorations.values()].filter(item => item.ui.kind === 'popupSelect').map(item => item.name)
  let active, residentScope
  ctx.effect(() => () => {active?.abort(); residentScope?.release()})
  return {names, release() { active?.abort(); active = undefined }, async open(name,port) {
    if ((commandSurface !== '$resident' && name !== commandSurface) || !names().includes(name)) throw Error('Command decoration changed')
    active?.abort()
    const life = active = new AbortController()
    const cleanup = fn => life.signal.addEventListener('abort',fn,{once:true})
    const resident = commandSurface === '$resident'
    const scope = resident ? (residentScope ??= sessions.retainAgentScope(session)) : sessions.retainAgentScope(session)
    if (!resident) cleanup(() => scope.release())
    // A resident shell owns the plugin callbacks. Their DSH context contains
    // only sessionId. Its exact host command was verified before this opening.
    let binding = scope.binding
    if (commandSurface !== '$resident') {
      const view = sessions.retain(session,{source:'commandCatalog',signal:life.signal})
      cleanup(() => view.release())
      binding = await view.ready
      life.signal.throwIfAborted()
      if (binding.session.getSnapshot().openState !== 'open') throw Error('Command session unavailable')
    }
    const popup = command.popupFor(binding.ctx)
    const removeConsume = binding.ctx.on('slash/input-consume-token',request => {
      if (request.guard.kind !== 'bare-token' || request.guard.token !== '/'+name) return false
      port.postMessage({type:'atomcode.dsh.command-consumed'})
      return true
    })
    cleanup(removeConsume)
    const decoration = command.live.decorations.get(name)
    if (!decoration?.available({sessionId:session})) throw Error('Command decoration unavailable')
    // Invoking only the chosen decoration also avoids upstream's fallback
    // to detached host execution when a decoration disappears.
    popup.open(name,decoration.ui,{sessionId:session},{via:'enter',token:'/'+name})
    const off = popup.state.subscribe(() => {
      if (!popup.state.getSnapshot().open) port.postMessage({type:'atomcode.dsh.command-closed'})
    })
    cleanup(() => {off(); popup.dismiss()})
    return binding.ctx
  }}
}
