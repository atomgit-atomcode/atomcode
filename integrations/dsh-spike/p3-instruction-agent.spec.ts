import {join, resolve} from 'node:path'
import {Context} from '@deepseek-ai/cordis'
import * as Instructions from '@deepseek-ai/dsh-agent-instructions'
import {expect,it} from 'vitest'
import {shadowFactory} from './sidecar/shadow.mjs'

const project = resolve('/project')

it('enters the original workspace instructions once and preserves their provenance across resume',async () => {
  const source = 'Use the original bridge fixture.'
  const signal = new AbortController().signal
  let seed = []
  async function start(resume) {
    const ctx = new Context()
    const host = async (method,p) => {
      if (method === 'fact/open') return {seed,resume,shadowEpoch:'epoch',workingDirectory:project}
      if (method === 'fact/commit') return p.shadowSeq
      if (method === 'workingDirectory/ensure') return project
      if (method === 'fs/resolve') return {targetKey:p.path,displayPath:p.path}
      if (method === 'fs/read') {
        let value
        if (p.read.kind === 'stat') {
          const info = p.path === join(project,'.git') ? {type:'directory',version:'root',size:64} :
            p.path === join(project,'AGENTS.md') ? {type:'file',version:'v1',size:source.length} : null
          value = JSON.stringify(info)
        } else { expect(p.path).toBe(join(project,'AGENTS.md')); value = source }
        return {base64:Buffer.from(value).toString('base64')}
      }
      throw Error('Unexpected request '+method)
    }
    const factory = await shadowFactory(ctx,'lead',host,false,false,false,project,true)
    await ctx.plugin(Instructions,{maxBytes:4096}).await()
    await factory.attach('lead')
    return {ctx,factory}
  }
  const messages = [{id:'user',role:'user',source:{kind:'user'},content:[{type:'text',text:'hello'}]}]
  const first = await start(false)
  try {
    const decision = await first.factory.preStep({session:'lead',turn:1,step:1,messages},signal)
    expect(decision.appended).toHaveLength(1)
    const injected = decision.appended[0]
    expect(injected.content[0].text).toContain(source)
    seed = [{type:'user/message',time:0,surfaceOp:'append',data:injected}]
  } finally { await first.ctx.fiber.dispose() }
  const resumed = await start(true)
  try {
    const decision = await resumed.factory.preStep({session:'lead',turn:2,step:1,messages},signal)
    expect(decision.appended).toEqual([])
  } finally { await resumed.ctx.fiber.dispose() }
})

it('replays pending edits, retries an unconfirmed offer, and consumes only the native injection',async () => {
  const ctx = new Context()
  const signal = new AbortController().signal
  const seed: any[] = []
  const factory = await shadowFactory(ctx,'lead',async (method,p) => {
    if (method === 'fact/open') return {seed:[...seed],nativeThrough:seed.length,resume:seed.length>0,shadowEpoch:'epoch'}
    if (method === 'fact/commit') {seed.push({seq:seed.length+1,at:0,extension:p.event}); return p.shadowSeq}
    if (method === 'session/read') {
      if (p.wait) return new Promise(() => {})
      return {records:[],through:p.after,more:false}
    }
    throw Error('Unexpected request '+method)
  })
  const message = (id:string) => ({id,role:'user',source:{kind:'plugin-note'},content:[{type:'text',text:id}]})
  const boundary = () => factory.preStep({session:'lead',turn:1,step:1,messages:[message('user')]},signal)
  try {
    await factory.attach('lead')
    await factory.run({commandId:'setup'},async () => {
      const inbox = factory.agentFor('lead').inbox
      inbox.append('next-step',message('a'))
      inbox.prepend('next-step',message('b'))
      expect(inbox.replace('a',message('c'))).toBe(true)
      expect(inbox.remove('b')).toBe(true)
      expect(() => inbox.append('next-turn',message('drive'))).toThrow('followup')
      return {}
    })
    expect((await boundary()).appended).toEqual([message('c')])
    expect(factory.agentFor('lead').inbox.nextStep).toEqual([])
    await factory.detach('lead')
    await factory.attach('lead')
    expect((await boundary()).appended).toEqual([message('c')])
    seed.push({seq:seed.length+1,at:0,extension:{type:'user/message',time:0,surfaceOp:'append',data:message('c')}})
    await factory.detach('lead')
    await factory.attach('lead')
    expect((await boundary()).appended).toEqual([message('c')])
    seed.push({seq:seed.length+1,at:0,native:{kind:'injected',text:'c',
      origin:{extension:{namespace:'dsh',id:'c',source:message('c').source}}}})
    await factory.detach('lead')
    await factory.attach('lead')
    expect((await boundary()).appended).toEqual([])
  } finally { await ctx.fiber.dispose() }
})
