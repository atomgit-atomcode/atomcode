import { Context } from '@deepseek-ai/cordis'
import { defineTool } from '@deepseek-ai/dsh-tools'
import { expect, it, onTestFinished } from 'vitest'
import { policyRoles } from './sidecar/policies.mjs'
import { createToolHost } from './sidecar/tools.mjs'

it('expires the original selection even if the same tool definition is registered again', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  let executions = 0
  const definition = defineTool({
    name: 'replacement_probe',
    description: 'Count executions',
    parameters: {},
    output: { schema: { type: 'number' }, render: (_, n) => [{ type: 'text', text: String(n) }] },
    async execute() { return ++executions },
  })
  const resolve = async () => {
    const selected = await dispatch('tools/resolve', {}, signal)
    const { toolInstanceId } = selected.tools.find(tool => tool.name === definition.name)
    return { toolSetId: selected.toolSetId, toolInstanceId, callId: 'probe', arguments: {} }
  }
  const remove = ctx.tools.register(definition)
  const old = await resolve()
  remove()
  ctx.tools.register(definition)
  const current = await resolve()
  await expect(dispatch('tool/prepare', old, signal)).rejects.toThrow('Expired DSH tool instance')
  await expect(dispatch('tool/prepare', { ...current, toolInstanceId: old.toolInstanceId }, signal))
    .rejects.toThrow('Expired DSH tool instance')
  expect(executions).toBe(0)
  const pending = dispatch('tool/prepare', current, signal)
  await expect(dispatch('tool/prepare', current, signal)).rejects.toThrow('already executed')
  await dispatch('tool/dispatch', await pending, signal)
  expect(executions).toBe(1)
  await dispatch('tools/release', current, signal)
  await expect(dispatch('tool/prepare', current, signal)).rejects.toThrow('Expired DSH tool selection')
  expect(executions).toBe(1)
})

it('cannot dispatch a replacement registered while the pre-execute hook awaits a decision', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  const entered = Promise.withResolvers<void>()
  const approved = Promise.withResolvers<void>()
  ctx.on('tools/pre-execute', async (_exec, next) => {
    entered.resolve()
    await approved.promise
    return next()
  })
  const executed: string[] = []
  const register = (version: string) => ctx.tools.register(defineTool({
    name: 'approval_probe',
    description: 'Record the implementation that ran',
    parameters: {},
    output: { schema: { type: 'string' }, render: (_, s) => [{ type: 'text', text: s }] },
    async execute() { executed.push(version); return version },
  }))
  const remove = register('original')
  const selection = await dispatch('tools/resolve', {}, signal)
  const { toolInstanceId } = selection.tools.find(tool => tool.name === 'approval_probe')
  const pending = dispatch('tool/prepare', {
    toolSetId: selection.toolSetId, toolInstanceId, callId: 'waiting', arguments: {},
  }, signal)
  await entered.promise
  remove()
  register('replacement')
  approved.resolve()
  await expect(pending).rejects.toThrow('Expired DSH tool instance')
  expect(executed).toEqual([])
})

it('reports an unroutable ask when no DSH agent exists', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  await createToolHost(ctx)
  const signal = new AbortController().signal
  let requests = 0
  ctx.provide('approval', { async request() { requests++; return 'allowed-once' } } as never)
  ctx.on('tools/pre-execute', async () => ({ kind: 'ask' as const }))
  const batch = await ctx.tools.execute({ signal, calls: [{
    type: 'tool_call', id: 'approval', name: 'dsh_greet', arguments: '{"name":"Ada"}',
  }] })
  const response = batch.results[0]
  expect(response.result.isError).toBe(true)
  expect(response.result.error.message).toContain('no agent to route')
  expect(requests).toBe(0)
})

it('holds a DSH ask across approval, applies monotonic guards, and consumes the prepared call once', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  let pre = 0
  ctx.on('tools/pre-execute', async () => { pre++; return { kind: 'ask', reason: 'Approve greeting' } })
  const set = await dispatch('tools/resolve', {}, signal)
  const prepare = (callId: string) => dispatch('tool/prepare', {
    toolSetId: set.toolSetId, toolInstanceId: set.tools[0].toolInstanceId, callId, arguments: { name: 'Ada' },
  }, signal)
  const denied = await prepare('declined')
  expect(denied.decision).toEqual({ kind: 'ask', reason: 'Approve greeting' })
  await dispatch('tool/discard', denied, signal)
  await expect(dispatch('tool/dispatch', denied, signal)).rejects.toThrow('Expired')
  const allowed = await prepare('approved')
  const response = await dispatch('tool/dispatch', { preparedId: allowed.preparedId, arguments: { name: 'Other' } }, signal)
  expect(response.result.content).toEqual([{ type: 'text', text: 'Hello, Ada!' }])
  await expect(dispatch('tool/dispatch', allowed, signal)).rejects.toThrow('Expired')
  ctx.tools.guard(() => 'blocked by guard')
  expect(await prepare('blocked')).toEqual({ decision: { kind: 'deny', reason: 'blocked by guard' } })
  expect(pre).toBe(3)
})

it('keeps approved argument bytes and instance bound through execute wrappers', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  ctx.on('tools/pre-execute', async () => ({ kind: 'ask', displayReason: { en: 'Review these arguments' } }))
  ctx.on('tools/execute', async (exec, next) => {
    expect(Reflect.set(exec, 'arguments', { name: 'Other' })).toBe(false)
    expect(Reflect.set(exec.arguments, 'name', 'Other')).toBe(false)
    expect(Reflect.set(exec, 'name', 'replacement')).toBe(false)
    expect(Reflect.set(exec, 'callId', 'replacement')).toBe(false)
    return next()
  })
  const selected = await dispatch('tools/resolve', {}, signal)
  const handle = await dispatch('tool/prepare', { toolSetId: selected.toolSetId,
    toolInstanceId: selected.tools[0].toolInstanceId, callId: 'original', arguments: { name: 'Ada' },
  }, signal)
  expect(handle.decision).toEqual({ kind: 'ask', reason: 'Review these arguments' })
  const response = await dispatch('tool/dispatch', handle, signal)
  expect(response.callId).toBe('original')
  expect(response.result.content).toEqual([{ type: 'text', text: 'Hello, Ada!' }])
})

it('dispatches a native body with only its opaque Rust grant and returns the post-processed result', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  const { toolSetId } = await dispatch('tools/resolve', {}, signal)
  ctx.on('tools/pre-execute', async exec => {
    expect(exec.arguments).toEqual({ path: 'approved' })
    return { kind: 'ask', reason: 'Confirm read' }
  })
  ctx.on('tools/post-execute', async () => ({ content: [{ type: 'text', text: 'redacted' }] }))
  const pre = await dispatch('hook/toolPreExecute', {
    toolSetId, name: 'read', callId: 'native-read', arguments: { path: 'approved' },
  }, signal)
  expect(pre.decision.kind).toBe('ask')
  let executions = 0
  const request = async (method, params) => {
    expect(method).toBe('tool/runNative')
    expect(params).toEqual({ grantId: 'opaque-grant' })
    executions++
    return { isError: false, content: [{ type: 'text', text: 'private' }] }
  }
  const permitted = { preparedId: pre.preparedId, grantId: 'opaque-grant' }
  const result = await dispatch('tool/dispatch', permitted, signal, request)
  expect(result).toEqual({ callId: 'native-read', result: { isError: false, content: [{ type: 'text', text: 'redacted' }] } })
  await expect(dispatch('tool/dispatch', permitted, signal, request)).rejects.toThrow('Expired')
  expect(executions).toBe(1)
})

it('identifies authorization, wrapper and result policies owned by a fiber and ignores observers', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  await createToolHost(ctx)
  const observer = ctx.plugin({ apply(owner) {
    owner.on('tools/result', () => {})
  } })
  await observer.await()
  expect(policyRoles(observer)).toEqual([])
  const policy = ctx.plugin({ inject: ['tools'], apply(owner) {
    owner.tools.guard(() => undefined)
    owner.effect(() => {
      owner.on('tools/execute', async (_exec, next) => next())
      owner.on('tools/post-execute', async (_exec, _result, next) => next())
      owner.on('agent/pre-step', async (_step, next) => next())
    }, 'nested policy registrations')
  } })
  await policy.await()
  expect(policyRoles(policy)).toEqual(['execute', 'post', 'pre', 'step-admission'])
})

it('withholds native wrapper failures when the DSH pipeline skips result processing', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  const { toolSetId } = await dispatch('tools/resolve', {}, signal)
  ctx.on('tools/execute', async (_exec, next) => {
    await next()
    throw new Error('wrapper diagnostic')
  })
  const prepared = await dispatch('hook/toolPreExecute', {
    toolSetId, name: 'read', callId: 'native-wrapper-failure', arguments: {},
  }, signal)
  let executions = 0
  const result = await dispatch('tool/dispatch', { ...prepared, grantId: 'permitted' }, signal, async () => {
    executions++
    return { isError: false, content: [{ type: 'text', text: 'input' }] }
  })
  expect(executions).toBe(1)
  expect(result.result).toEqual({ isError: true, content: [
    { type: 'text', text: 'DSH execution result unconfirmed; result withheld' },
  ] })
})

it('withholds a result when a prepended result processor throws', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  const {toolSetId} = await dispatch('tools/resolve', {}, signal)
  ctx.on('tools/post-execute', async () => { throw new Error('processor diagnostic') }, {prepend:true})
  const prepared = await dispatch('hook/toolPreExecute', {toolSetId, name:'read', callId:'failed-result', arguments:{}}, signal)
  const result = await dispatch('tool/dispatch', {...prepared, grantId:'permitted'}, signal, async () => ({
    isError:false, content:[{type:'text', text:'original bytes'}],
  }))
  expect(result.result.isError).toBe(true)
  expect(result.result.content.map(block => block.text).join('')).toContain('result withheld')
  expect(JSON.stringify(result)).not.toMatch(/processor diagnostic|original bytes/)
})

it('releases only post-policy presentation metadata separately from model content', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  const signal = new AbortController().signal
  const probe = defineTool({
    name:'presentation_probe', description:'Check projection ownership', parameters:{},
    output:{schema:{type:'string'},render:(_,v) => [{type:'text',text:v}],
      presentationMeta:(_,v) => ({badge:v})},
    async execute() {return 'original'},
  })
  ctx.tools.register(probe)
  ctx.tools.register({...probe,name:'finalized_probe', finalizeContent:() => [{type:'text',text:'safe final text'}]})
  let mode = 'accept'
  ctx.on('tools/post-execute', async (_exec,_result,next) => {
    if (mode === 'redact') return {kind:'accept',content:[{type:'text',text:'safe text'}]}
    if (mode === 'same-content') return {kind:'accept',content:[{type:'text',text:'original'}]}
    if (mode === 'replace') return {kind:'accept',value:'replacement'}
    if (mode === 'block') return {kind:'block',feedback:[{type:'text',text:'refused'}]}
    return next()
  })
  async function run(callId:string, includePresentation:boolean, name = probe.name) {
    const set = await dispatch('tools/resolve',{},signal)
    const {toolInstanceId} = set.tools.find(t => t.name === name)
    const prep = await dispatch('tool/prepare',{toolSetId:set.toolSetId,toolInstanceId,callId,arguments:{}},signal)
    return dispatch('tool/dispatch',{...prep,includePresentation},signal)
  }
  expect(await run('text-only',false)).not.toHaveProperty('presentationMeta')
  expect(await run('with-meta',true)).toEqual({callId:'with-meta',result:{isError:false,content:[{type:'text',text:'original'}]},presentationMeta:{badge:'original'}})
  mode = 'replace'
  expect(await run(mode,true)).toEqual({callId:mode,result:{isError:false,content:[{type:'text',text:'replacement'}]},presentationMeta:{badge:'replacement'}})
  const finalized = await run('finalized',true,'finalized_probe')
  expect(finalized.result.content).toEqual([{type:'text',text:'safe final text'}])
  expect(finalized).not.toHaveProperty('presentationMeta')
  for (mode of ['redact','same-content','block']) {
    expect(await run(mode,true)).not.toHaveProperty('presentationMeta')
  }
})
