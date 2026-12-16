// Review point 3: a plugin holding the real Agent can drive it. What happens
// when a third-party plugin calls followup()/steer() on a shadow agent?
import { describe, expect, it } from 'vitest'
import { Context } from '@deepseek-ai/cordis'
import { brandString } from '@deepseek-ai/dsh-brand'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import LlmRuntime, { createUserMessage } from '@deepseek-ai/dsh-llm'
import SessionStore from '@deepseek-ai/dsh-session-store'
import type { SessionId } from '@deepseek-ai/dsh-session'
import SessionProjectionRegistry from '@deepseek-ai/dsh-session-projection'
import AgentRegistry, { type AgentHandle } from '@deepseek-ai/dsh-agent'
import AgentLoop from '@deepseek-ai/dsh-agent-loop'
import ToolRuntime from '@deepseek-ai/dsh-tools'
import * as NativeToolRegistry from '@deepseek-ai/dsh-tool-registry-native'
import { ShadowSessionData } from './sidecar/session-data.mjs'

async function compose() {
  const ctx = new Context()
  for (const p of [ShadowSessionData, SystemPrompt, LlmRuntime, SessionStore, SessionProjectionRegistry, AgentRegistry, ToolRuntime, NativeToolRegistry, AgentLoop]) {
    await ctx.plugin(p as never)
  }
  return ctx
}

describe('shadow agent woken by a plugin', () => {
  it('followup() makes the dormant loop run a turn of its own', async () => {
    const ctx = await compose()
    const statuses: string[] = []
    const errors: string[] = []
    ctx.on('agent/status', ({ status }) => { statuses.push(JSON.stringify(status)) })
    ctx.on('agent/error', (p) => { errors.push(String((p as { error?: unknown }).error)) })
    let handle: AgentHandle | undefined
    await ctx.plugin(Object.assign(async (owner: Context) => {
      handle = await owner.agents.create({ sessionId: brandString<SessionId>('wake'), agentOptions: { provider: 'atomcode', model: 'shadow' } })
    }, { inject: ['agents'] }))
    const agent = handle!.agent
    // What a misbehaving (or simply dsh-native) plugin could do:
    agent.followup(createUserMessage({ content: [{ type: 'text', text: 'run on your own' }], source: { kind: 'user' } }))
    await Promise.race([agent.whenIdle(), new Promise(r => setTimeout(r, 3000))])
    const types = agent.session.snapshotEvents().map((e: { type: string }) => e.type)
    console.log('statuses:', statuses)
    console.log('errors:', errors)
    console.log('session types:', types)
    // The loop is NOT inert: it opened a turn on its own.
    expect(types).toContain('turn/start')
    await handle!.dispose()
  })
})
