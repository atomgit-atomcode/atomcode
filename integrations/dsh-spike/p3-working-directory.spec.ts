import {Context} from '@deepseek-ai/cordis'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import Tools from '@deepseek-ai/dsh-tools'
import * as NativeExecutor from '@deepseek-ai/dsh-tool-executor-native'
import * as WorkingDirectoryTool from '@deepseek-ai/dsh-tool-working-directory'
import {expect, it, vi} from 'vitest'
import {shadowFactory} from './sidecar/shadow.mjs'

it('runs the original working_directory reader for each live agent and retires stale sessions', async () => {
  const ctx = new Context()
  const directories = {lead:'/workspace', scout:'/worktrees/scout'}
  const host = vi.fn(async (method, params) => {
    const cwd = directories[params.session]
    if (method === 'fact/open') return {seed:[],shadowEpoch:params.session,workingDirectory:cwd,originalDirectory:cwd}
    if (method === 'workingDirectory/ensure') return cwd
    throw new Error('Unexpected host request: ' + method)
  })
  const factory = await shadowFactory(ctx,'lead',host,false,false,false,directories.lead)
  try {
    for (const plugin of [SystemPrompt,Tools,NativeExecutor,WorkingDirectoryTool]) await ctx.plugin(plugin as never).await()
    for (const [id,cwd] of Object.entries(directories)) {
      await factory.attach(id)
      const agent = ctx.agents.get(id as never)!
      const signal = new AbortController().signal
      const call = {type:'tool_call',id:'where',name:'working_directory',arguments:'{}'} as never
      const reply = await ctx.tools.execute({agent,signal,calls:[call]})
      expect(reply.results[0].result).toMatchObject({isError:false,value:{cwd},content:[{type:'text',text:cwd}]})
      expect(agent.session.header.cwd).toBe(cwd)
      expect(ctx.workingDirectory.get(agent.session)).toBe(cwd)
      const stop = new AbortController()
      stop.abort()
      await expect(ctx.workingDirectory.ensure(agent,stop.signal)).rejects.toHaveProperty('name','AbortError')
      expect(host.mock.calls.filter(([method,p]) => method === 'workingDirectory/ensure' && p.session === id)).toHaveLength(1)
      host.mockRejectedValueOnce(new Error('working directory unavailable'))
      await expect(ctx.workingDirectory.ensure(agent)).rejects.toHaveProperty('code','WORKING_DIRECTORY_UNAVAILABLE')
      await expect(ctx.workingDirectory.set(agent,'subdir')).rejects.toThrow('AtomCode /cd')
      expect(ctx.workingDirectory.get(agent.session)).toBe(cwd)
      await factory.detach(id)
      expect(() => ctx.workingDirectory.get(agent.session)).toThrow('No live')
    }
  } finally { await ctx.fiber.dispose() }
})
