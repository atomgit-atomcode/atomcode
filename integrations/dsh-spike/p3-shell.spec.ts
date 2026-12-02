// Check what the host must supply before exposing the upstream shell to plugins.
import {Context} from '@deepseek-ai/cordis'
import type {SubprocessSpawnSpec} from '@deepseek-ai/dsh-subprocess'
import {installShell} from './sidecar/shell.mjs'
import LocalBashExecutor from '@deepseek-ai/dsh-bash-local'
import {expect,it,vi} from 'vitest'

it('runs the original shell over a private subprocess service and keeps its native handle contract',async () => {
  const ctx = new Context()
  const host = ctx.isolate('subprocess')
  const completion = Promise.withResolvers<{exitCode:number,signal:null}>()
  let output = ''
  const reader = (value:() => string) => ({readFrom(offset:number) {
    const bytes = Buffer.from(value())
    return {text:bytes.subarray(offset).toString(),nextOffset:bytes.length,lossy:false}
  }})
  const spawn = vi.fn((_spec:SubprocessSpawnSpec) => ({
    collected:{stdout:reader(() => output),stderr:reader(() => '')},
    done:completion.promise,terminate:vi.fn(),waitForExit:async () => true,
  }))
  try {
    host.provide('subprocess',{spawn})
    await host.plugin(LocalBashExecutor,{cwd:'/session'}).await()
    expect(ctx.subprocess).toBeUndefined()
    const sandboxPolicy = {mode:'read-only' as const,workspaceRoot:'/session'}
    const spec = ctx.shell.resolve({
      command:'fixture', stdin:'payload',onExpiry:'none',sandboxPolicy,
      env:{EXAMPLE:'value',DSH_SESSION_ID:'caller'},dshEnv:{DSH_SESSION_ID:'managed'},
    })
    expect(spec.sandboxPolicy).toEqual(sandboxPolicy)
    const proc = await ctx.shell.execute(spec)
    expect(spawn).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      argv:['bash','-c','fixture'],cwd:'/session',stdio:expect.objectContaining({stdin:{data:'payload'}}),
      env:expect.objectContaining({EXAMPLE:'value',DSH_SESSION_ID:'managed'}),
    }))
    // A bridge which waited for subprocess.spawn would have lost both the
    // requested confinement and the distinction between the two env maps.
    expect(spawn.mock.calls[0][0]).not.toHaveProperty('sandboxPolicy')
    expect(proc.status).toBe('running')
    output = 'first'
    expect(proc.readOutput().delta).toBe('first')
    output += ' second'
    expect(proc.readOutput().delta).toBe(' second')
    expect(proc.observed.stdout.readFrom(0).text).toBe(output)
    completion.resolve({exitCode:7,signal:null})
    await proc.done
    expect(proc.readOutput().delta).toBe('')
    expect(await proc.result()).toMatchObject({exitCode:7,timedOut:false,aborted:false,stdout:{text:output}})
    expect(proc.kill()).toBe(false)
  } finally { await ctx.fiber.dispose() }
})

it('reports a native deadline and preserves an unconfirmed cancellation error',async () => {
  const ctx = new Context()
  const owner = {session:'fixture',epoch:1,cwd:'/session',signal:new AbortController().signal}
  const terminal = Promise.withResolvers<never>()
  let count = 0
  const empty = {totalBytes:0,text:''}
  try {
    await installShell(ctx,() => owner,async () => {
      if (++count === 1) return {timedOut:true,stdout:empty,stderr:empty,exitCode:null,signalNumber:9}
      return terminal.promise
    })
    const spec = ctx.shell.resolve({command:'fixture',onExpiry:'none'})
    const expired = await ctx.shell.execute(spec)
    expect(await expired.result()).toMatchObject({timedOut:true,aborted:false,signal:'SIGKILL'})
    const running = await ctx.shell.execute(spec)
    expect(running.kill()).toBe(true)
    terminal.reject(new Error('could not observe process range'))
    await expect(running.result()).rejects.toThrow('could not observe process range')
    await expect(running.result()).rejects.toThrow('could not observe process range')
  } finally { await ctx.fiber.dispose() }
})

it.each(['owner','native'])('reports a %s cancellation when a plugin omits its signal',async source => {
  const ctx = new Context()
  const owner = new AbortController()
  const terminal = Promise.withResolvers<object>()
  let requestSignal: AbortSignal | undefined
  try {
    await installShell(ctx,() => ({session:'fixture',epoch:1,cwd:'/session',signal:owner.signal}),
      async (_method, _params, signal) => { requestSignal = signal; return terminal.promise })
    const proc = await ctx.shell.execute(ctx.shell.resolve({command:'fixture',onExpiry:'none'}))
    expect(proc.status).toBe('running')
    if (source === 'owner') owner.abort()
    expect(requestSignal?.aborted).toBe(source === 'owner')
    terminal.resolve({cancelled:true,exitCode:null,signalNumber:null})
    await proc.done
    expect(proc.status).toBe('killed')
    expect(await proc.result()).toMatchObject({aborted:true,timedOut:false,exitCode:null})
    expect(proc.readOutput().delta).toBe('')
  } finally { await ctx.fiber.dispose() }
})

it('exposes host-released byte tails on the original running handle', async () => {
  const ctx = new Context()
  const owner = {session:'fixture',epoch:1,cwd:'/session',signal:new AbortController().signal}
  const terminal = Promise.withResolvers<object>()
  let publish!: (value:object) => void
  try {
    await installShell(ctx,() => owner,(_method,_params,_signal,{onProgress}) => {
      publish = onProgress
      return terminal.promise
    })
    const handle = await ctx.shell.execute(ctx.shell.resolve({command:'fixture',stdoutMaxBytes:3,onExpiry:'none'}))
    const update = (stream:string,totalBytes:number,text:string) =>
      publish({stream,totalBytes,base64:Buffer.from(text).toString('base64')})
    update('stdout',2,'ab')
    expect(handle.status).toBe('running')
    expect(handle.readOutput().delta).toBe('ab')
    update('stdout',5,'cde')
    update('stdout',2,'ab')
    update('stderr',1,'!')
    expect(handle.observed.stdout.readFrom(0)).toEqual({text:'cde',nextOffset:5,lossy:true})
    expect(handle.readOutput().delta).toBe('cde\n[stderr]\n!')
    terminal.resolve({stdout:{text:'cde',totalBytes:5},stderr:{text:'!',totalBytes:1},exitCode:0})
    await handle.done
    expect(handle.readOutput().delta).toBe('')
    expect((await handle.result()).stdout).toMatchObject({text:'cde',truncated:true})
  } finally { await ctx.fiber.dispose() }
})
