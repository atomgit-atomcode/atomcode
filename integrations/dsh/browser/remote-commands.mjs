import {randomUUID} from '@deepseek-ai/dsh-util-crypto'
import { installConnection } from '@deepseek-ai/dsh-client-connection/client'
import * as gateway from '@deepseek-ai/dsh-api-gateway/client'
import * as registry from '@deepseek-ai/dsh-typert-registry/client'
import commands from 'atomcode-dsh-command-descriptor'

function exchange(token, agentId, action, signal) {
  signal.throwIfAborted()
  return new Promise((resolve,reject) => {
    const {port1,port2} = new MessageChannel()
    const finish = () => { signal.removeEventListener('abort',cancel); port1.close() }
    const cancel = () => {
      port1.postMessage('cancel')
      finish()
      reject(signal.reason)
    }
    signal.addEventListener('abort',cancel,{once:true})
    port1.onmessage = ({data}) => {
      finish()
      if (data.error) reject(Error(data.error))
      else resolve(data.value)
    }
    parent.postMessage({type:'atomcode.dsh.command',token,agentId,action},'*',[port2])
  })
}

export async function installRemoteCommands(ctx,token,session) {
  let catalog
  async function call(channel,method,{args},signal) {
    if (channel !== '/api' || args.agentId !== session) throw Error('Command session unavailable')
    const send = action => exchange(token,session,action,signal)
    if (method === 'commands/list') {
      catalog = await send({method:'list'})
      return {ok:true,value:catalog.map(entry => entry.descriptor)}
    }
    if (method !== 'commands/execute') throw Error('Unsupported DSH remote method')
    const match = /^\/([a-z][a-z0-9_-]*)(?=$|[\t\n\r ])/u.exec(args.line)
    if (!match) return {ok:true,value:undefined}
    const entries = catalog ?? await send({method:'list'})
    const entry = entries.find(candidate => candidate.descriptor.name === match[1])
    if (!entry) return {ok:true,value:undefined}
    const value = await send({method:'execute',name:match[1],instance:entry.instance,
      args:args.line.slice(match[0].length),submittedAttachments:args.submittedAttachments})
    return {ok:true,value}
  }
  async function* open(channel,endpoint,payload,signal) {
    if (channel !== '/api' || endpoint !== '$events' || Object.keys(payload?.args ?? {}).length)
      throw Error('Unsupported DSH browser stream')
    const send = action => exchange(token,session,action,signal)
    const initial = await send({method:'events/open'})
    let after = initial.revision
    yield {type:'ready',clientId:randomUUID(),host:{home:initial.home}}
    for (;;) {
      const revision = await send({method:'events/next',after})
      if (revision !== after) {
        after = revision
        yield {type:'emit',event:'commands/change',args:[]}
      }
    }
  }
  const unsupported = () => { throw Error('DSH browser stream carrier unavailable') }
  await ctx.plugin(registry)
  installConnection(ctx,{interactions:'answer',location:{hostname:'plugin.invalid'},
    transport:{rpc:{call,open},createWebSocket:unsupported}})
  await ctx.plugin(gateway)
  await ctx.remote.$mount(commands)
}
