// Production shadow with independently controlled host commit acknowledgements.
import { Context } from '@deepseek-ai/cordis'
import { expect, it } from 'vitest'
import { shadowFactory } from './sidecar/shadow.mjs'

it('concurrent calls keep their own fact origins and confirmation barriers', async () => {
  const ctx = new Context()
  const commits: { seq: number, origin: string, ack: () => void }[] = []
  let append!: (value: string) => void
  ctx.on('agent/created', ({agent}) => {
    append = content => agent.session.append('todo/write', {todos: [{content, status:'pending'}]})
  })
  const host = async (method: string, params: any) => {
    if (method === 'fact/open') return {seed: [], resume:false, shadowEpoch:'test'}
    expect(method).toBe('fact/commit')
    return new Promise(resolve => commits.push({
      seq: params.shadowSeq, origin:params.origin.callId, ack: () => resolve(params.shadowSeq),
    }))
  }
  const shadow = await shadowFactory(ctx, 'lead', host)
  await shadow.attach()
  const run = (callId: string) => shadow.run({callId}, async () => {
    append(callId)
    return {callId}
  })
  const a = run('a')
  const b = run('b')
  expect(commits.map(({seq,origin}) => [seq,origin])).toEqual([[1,'a'],[2,'b']])
  let aFinished = false
  void a.then(() => { aFinished = true })
  // Rust may have written both records before the earlier RPC response arrives.
  commits[1].ack()
  expect(await b).toEqual({callId:'b',factsThrough:2})
  expect(aFinished).toBe(false)
  commits[0].ack()
  expect(await a).toEqual({callId:'a',factsThrough:1})
})

it('keeps member commits and subscriptions with their own shadow lifetime', async () => {
  const ctx = new Context()
  const writes: Array<[string, number, string]> = []
  const subscriptions = new Map<string, AbortSignal>()
  const shadow = await shadowFactory(ctx, 'lead', async (method, params, signal) => {
    const {session} = params
    if (method === 'fact/open') return {seed:[], resume:false, shadowEpoch:session, nativeThrough:0}
    if (method === 'session/read') {
      if (!params.wait) return {records:[], through:0}
      subscriptions.set(session,signal)
      return new Promise((_,reject) => signal.addEventListener('abort', () => reject(signal.reason), {once:true}))
    }
    expect(method).toBe('fact/commit')
    writes.push([session,params.shadowSeq,params.origin.callId])
    return params.shadowSeq
  })
  await Promise.all([shadow.attach(), shadow.attach('member')])
  async function run(id: string) {
    return shadow.run({callId:id}, async () => {
      shadow.agentFor(id).session.append('todo/write',{todos:[]})
      return {id}
    },0,id)
  }
  expect(await Promise.all([run('lead'),run('member')])).toEqual([
    {id:'lead',factsThrough:1},{id:'member',factsThrough:1},
  ])
  const oldMember = shadow.agentFor('member')
  await shadow.detach('member')
  expect(subscriptions.get('member')?.aborted).toBe(true)
  expect(subscriptions.get('lead')?.aborted).toBe(false)
  expect(shadow.agentFor('member')).toBeUndefined()
  await shadow.attach('member')
  expect(shadow.agentFor('member')).not.toBe(oldMember)
  await run('member')
  await run('lead')
  expect(writes).toEqual([['lead',1,'lead'],['member',1,'member'],['member',1,'member'],['lead',2,'lead']])
  await shadow.detach('member')
  await shadow.detach('lead')
  await ctx.fiber.dispose()
})

it('waits for facts in both logs when a member tool writes to its lead', async () => {
  const ctx = new Context()
  const commits = new Map<string,{origin:string,ack:()=>void}>()
  const shadow = await shadowFactory(ctx,'lead', async (method,params) => {
    if (method === 'fact/open') return {seed:[],resume:false,shadowEpoch:params.session}
    expect(method).toBe('fact/commit')
    return new Promise(resolve => commits.set(params.session,{
      origin:params.origin.callId, ack:() => resolve(params.shadowSeq),
    }))
  })
  await Promise.all([shadow.attach(),shadow.attach('member')])
  let done = false
  const result = shadow.run({callId:'member-call'},async () => {
    for (const id of ['member','lead']) shadow.agentFor(id).session.append('todo/write',{todos:[]})
    return {}
  },0,'member').then(value => {done = true; return value})
  expect([...commits.values()].map(commit => commit.origin)).toEqual(['member-call','member-call'])
  commits.get('member')!.ack()
  await new Promise(resolve => setImmediate(resolve))
  expect(done).toBe(false)
  commits.get('lead')!.ack()
  expect(await result).toEqual({factsThrough:1})
  await shadow.detach('member')
  await shadow.detach('lead')
  await ctx.fiber.dispose()
})

it('dispatches pre-step to the bound agent and rejects changes to the host input', async () => {
  const ctx = new Context()
  try {
    let mode = 'append'
    ctx.on('agent/pre-step', async ({agent}, next) => {
      const decision = await next()
      if (decision.kind === 'reject') return decision
      if (mode === 'deny') return {kind:'reject'}
      if (mode === 'rewrite') return {kind:'enter', messages:[]}
      return {...decision, messages:[...decision.messages, {
        id:'from-plugin', role:'user', source:{kind:'test'}, content:[{type:'text',text:agent.id}],
      }]} as typeof decision
    })
    const shadow = await shadowFactory(ctx,'lead', async () => ({seed:[], resume:false, shadowEpoch:'test'}))
    await shadow.attach()
    const input = {id:'input',role:'user',source:{kind:'user'},content:[{type:'text',text:'hello'}]}
    const params = {session:'lead',messages:[input],turn:1,step:1,modelSelection:{provider:'host', model:'model'}}
    const dispatch = () => shadow.preStep(params, new AbortController().signal)
    expect(await dispatch()).toEqual({kind:'enter',appended:[{id:'from-plugin',role:'user',
      source:{kind:'test'},content:[{type:'text',text:'lead'}]}],factsThrough:0})
    mode = 'deny'
    expect(await dispatch()).toEqual({kind:'reject',factsThrough:0})
    mode = 'rewrite'
    await expect(dispatch()).rejects.toThrow('changed claimed input')
    await shadow.detach('lead')
    await expect(dispatch()).rejects.toThrow('Unknown pre-step agent')
  } finally { await ctx.fiber.dispose() }
})

it('waits for the stopping member’s fact and propagates a cancelled listener', async () => {
  const ctx = new Context()
  const committed = Promise.withResolvers<void>()
  const ack = Promise.withResolvers<number>()
  const waiting = Promise.withResolvers<void>()
  const observed: string[] = []
  ctx.on('agent/turn-stopping', async ({agent, turn, signal}) => {
    observed.push(agent.id)
    if (turn === 2) {
      waiting.resolve()
      await new Promise<void>(resolve => signal.addEventListener('abort', () => resolve(), {once:true}))
      return
    }
    agent.session.append('todo/write',{todos:[]})
  })
  try {
    const shadow = await shadowFactory(ctx,'lead',async (method, params) => {
      if (method === 'fact/open') return {seed:[],resume:false,shadowEpoch:'test'}
      expect([method,params.session,params.origin,params.shadowSeq]).toEqual(['fact/commit','member',{listener:true},1])
      committed.resolve()
      return ack.promise
    })
    await shadow.attach()
    await shadow.attach('member')
    const stop = new AbortController()
    let finished = false
    const result = shadow.turnStopping({session:'member',turn:1},stop.signal).then(reply => {
      finished = true
      return reply
    })
    await committed.promise
    expect(finished).toBe(false)
    ack.resolve(1)
    expect(await result).toEqual({factsThrough:1})
    const cancelled = shadow.turnStopping({session:'lead',turn:2},stop.signal)
    await waiting.promise
    stop.abort(new Error('turn cancelled'))
    await expect(cancelled).rejects.toThrow('turn cancelled')
    expect(observed).toEqual(['member','lead'])
    await shadow.detach('member')
    await shadow.detach('lead')
  } finally { await ctx.fiber.dispose() }
})

it('executes slash commands in the selected registry and confirms command/done before replying', async () => {
  const ctx = new Context()
  const done = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  const facts: any[] = []
  try {
    const shadow = await shadowFactory(ctx,'lead',async (method,params) => {
      if (method === 'fact/open') return {seed:[],resume:false,shadowEpoch:'test'}
      expect(method).toBe('fact/commit')
      facts.push(params)
      if (params.event.type === 'command/done') {
        done.resolve()
        await release.promise
      }
      return params.shadowSeq
    })
    await shadow.attach()
    await shadow.attach('member')
    const member = shadow.agentFor('member')
    await member.ctx.inject(['commands'], scoped => {
      scoped.commands.register({name:'local',description:'Only on this member',
        handler:({agent,rawInput}) => ({kind:'success',text:agent.id+rawInput})})
    }).await()
    const signal = new AbortController().signal
    expect((await shadow.listCommands({session:'lead'},signal)).map(c => c.name)).not.toContain('local')
    expect((await shadow.listCommands({session:'member'},signal)).map(c => c.name)).toContain('local')
    expect((await shadow.executeCommand({session:'lead',line:'/local x'},signal)).execution).toBeNull()
    let returned = false
    const running = shadow.executeCommand({session:'member',line:'/local  exact'},signal).then(r => { returned = true; return r })
    await done.promise
    expect(returned).toBe(false)
    release.resolve()
    const reply = await running
    expect(reply.execution.result).toEqual({kind:'success',text:'member  exact'})
    expect(reply.factsThrough).toBe(2)
    expect(facts.map(f => [f.session,f.event.type,f.event.data.commandId])).toEqual([
      ['member','command/run',reply.execution.commandId],['member','command/done',reply.execution.commandId]])
    expect(typeof facts[0].origin.commandId).toBe('string')
    expect(facts[0].origin).toEqual(facts[1].origin)
    await shadow.detach('member')
    await expect(shadow.listCommands({session:'member'},signal)).rejects.toThrow('Unknown command agent')
    await shadow.detach('lead')
  } finally { release.resolve(); await ctx.fiber.dispose() }
})
