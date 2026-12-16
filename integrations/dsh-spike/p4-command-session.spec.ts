// Exercise the pinned command stack on a real projected Session. The Remote
// carrier is in-process here; the test does not grant an iframe history access.
import { expect, it } from 'vitest'
import { Context } from '@deepseek-ai/cordis'
import Sessions from '@deepseek-ai/dsh-session-store'
import { ShadowSessionData } from './sidecar/session-data.mjs'
import Projections from '@deepseek-ai/dsh-session-projection'
import { RemoteStream } from '@deepseek-ai/dsh-api-gateway/client'
import { LocaleRuntime } from '@deepseek-ai/dsh-client-locale/client'
import { InputTriggerService } from '@deepseek-ai/dsh-client-ui-input-trigger/client'
import { CommandUiRuntime } from '@deepseek-ai/dsh-client-ui-commands/client'
import { ClientSessions } from '../../packages/api/session-controller/src/client/sessions/service.ts'
import { liveSessionHistory } from './sidecar/session-history.mjs'
import { nativeHistory } from './sidecar/history.mjs'

it('opens a decorated command against projected history and retires its exact client scope', async () => {
  const host = new Context()
  const client = new Context()
  const id = 'atomcode-lead'
  const selected = []
  try {
    for (const plugin of [ShadowSessionData, Sessions, Projections]) await host.plugin(plugin)
    const headless = host.sessions.prepare(await host.sessionData.create('without-cwd'), {mode:'create'})
    const removeHeadless = host.sessions.enter(headless)
    host.effect(() => removeHeadless)
    const shadow = host.sessions.prepare(await host.sessionData.create(id,{cwd:'/fixture'}), {mode:'create'})
    const detach = host.sessions.enter(shadow)
    host.sessions.announce(shadow)
    host.effect(() => detach)
    expect(host.sessions.get(id)).toBe(shadow)
    const project = nativeHistory(id)
    function append(seq, native) {
      for (const event of project({seq,at:1000+seq,native})) {
        shadow.append(event.type,event.data,event.surfaceOp ? {surfaceOp:event.surfaceOp} : undefined)
      }
    }
    append(1,{kind:'turn_start',turn:1})
    append(2,{kind:'user_message',turn:1,text:'visible before opening'})
    const history = liveSessionHistory(host)
    const bound = {session:shadow,tail:Promise.resolve()}
    await expect(history.page({session:headless,tail:Promise.resolve()},
      {address:{kind:'session',sessionId:headless.id}},new AbortController().signal))
      .rejects.toMatchObject({code:'session/not-found'})
    await expect(history.page(bound,{address:{kind:'session',sessionId:headless.id}},new AbortController().signal))
      .rejects.toThrow('binding changed')
    const address = {kind:'session',sessionId:id}
    const denied = Promise.withResolvers()
    const blocked = history.page({session:shadow,tail:denied.promise},{address},new AbortController().signal)
    // No page may escape a commit that failed, including an already captured cut.
    denied.reject(Error('uncertain commit'))
    await expect(blocked).rejects.toThrow('uncertain commit')
    const stop = new AbortController()
    const awaiting = history.page({session:shadow,tail:new Promise(() => {})},{address},stop.signal)
    stop.abort(Error('reader cancelled'))
    await expect(awaiting).rejects.toThrow('reader cancelled')
    const generation = {id:1,host:{home:'/fixture'}}
    const commands = {list:async session => {
      expect(session).toBe(id)
      return {ok:true,value:[{name:'choose',description:'Choose a fixture'}]}
    }}
    const remote = {
      commands,
      $on:(name,fn) => client.on(name,fn),
      $stream:options => new RemoteStream({generation:{getSnapshot:() => generation,subscribe:() => () => {}}},options),
      session:{follow:(request,signal) => {
        expect(request.address).toEqual({kind:'session',sessionId:id})
        return history.follow(bound,request,signal)
      }},
    }
    client.provide('remote',remote)
    client.provide('remote.commands',commands)
    client.provide('locale',new LocaleRuntime(client,undefined,{languages:['en'],preference:'en'}))
    const sessions = new ClientSessions(client,remote)
    const view = sessions.retainAgentScope(id)
    // A gateway scope does not open history; the browser bridge also retains a connected view.
    const opened = sessions.retain(id,{source:'commandCatalog'})
    try {
      const binding = view.binding
      await opened.ready
      await client.plugin(InputTriggerService)
      await client.plugin(CommandUiRuntime)
      client.commandUi.decorate({name:'choose',available:() => true,ui:{kind:'popupSelect',
        options:async () => [{id:'first',label:'First choice'}],
        onSelect:(option,session) => {selected.push([session.sessionId,option.id])},
      }})
      const consumed = []
      binding.ctx.on('slash/input-consume-token', request => { consumed.push(request.guard); return true })
      const input = client.inputTriggers.sessionOf(binding.ctx)
      expect(await input.adjudicate('/choose',new AbortController().signal,{attachments:0})).toBe('handled')
      const popup = client.commandUi.popupFor(binding.ctx)
      await expect.poll(() => popup.state.getSnapshot().options.length).toBe(1)
      expect(binding.session.getSnapshot().openState).toBe('open')
      const entries = () => binding.eventSource.getSnapshot().entries.map(entry => entry.event)
      expect(entries().map(event => event.type)).toEqual(['turn/start','user/message'])
      expect(entries()[1].data.content[0].text).toBe('visible before opening')
      append(3,{kind:'turn_end',turn:1,stop:'Stopped'})
      await expect.poll(() => entries().map(event => event.seq)).toEqual([0,1,2])
      await popup.select(0)
      expect(selected).toEqual([[id,'first']])
      expect(consumed).toEqual([{kind:'bare-token',token:'/choose'}])
      expect(popup.state.getSnapshot().open).toBe(false)
      opened.release()
      view.release()
      expect(sessions.binding(id)).toBeUndefined()
      expect(() => client.commandUi.popupFor(binding.ctx)).toThrow(/retained Session scope/)
    } finally {
      opened.release()
      view.release()
    }
  } finally {
    await client.fiber.dispose()
    await host.fiber.dispose()
  }
})
