// Real, unmodified dsh plugin packages mounted on the minimal composition
// plus a shadow agent. Nothing from dsh-base, no LLM adapter, loop dormant.
import { describe, expect, it } from 'vitest'
import { Context } from '@deepseek-ai/cordis'
import { brandString } from '@deepseek-ai/dsh-brand'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import LlmRuntime, { createUserMessage, type ToolCallId } from '@deepseek-ai/dsh-llm'
import SessionStore from '@deepseek-ai/dsh-session-store'
import type { SessionId } from '@deepseek-ai/dsh-session'
import SessionProjectionRegistry from '@deepseek-ai/dsh-session-projection'
import AgentRegistry, { agentEvents, type AgentHandle } from '@deepseek-ai/dsh-agent'
import AgentLoop from '@deepseek-ai/dsh-agent-loop'
import ToolRuntime from '@deepseek-ai/dsh-tools'
import * as NativeToolRegistry from '@deepseek-ai/dsh-tool-registry-native'
import { ShadowSessionData } from './sidecar/session-data.mjs'
import CommandRuntime from '@deepseek-ai/dsh-commands'

import * as TimeContext from '@deepseek-ai/dsh-time-context'
import * as TimeoutPolicy from '@deepseek-ai/dsh-tool-call-timeout-policy'
import * as ToolTodo from '@deepseek-ai/dsh-tool-todo'
import * as PlanMode from '@deepseek-ai/dsh-plan-mode'
import * as RepeatToolReminder from '@deepseek-ai/dsh-repeat-tool-reminder'
import * as AgentInstructions from '@deepseek-ai/dsh-agent-instructions'

const STATE = ['PENDING', 'LOADING', 'ACTIVE', 'FAILED', 'DISPOSED', 'UNLOADING']

async function compose() {
  const ctx = new Context()
  for (const p of [ShadowSessionData, SystemPrompt, LlmRuntime, SessionStore, SessionProjectionRegistry, AgentRegistry, ToolRuntime, NativeToolRegistry, AgentLoop, CommandRuntime]) {
    await ctx.plugin(p as never)
  }
  return ctx
}

describe('real dsh plugins on the shadow composition', () => {
  it('mounts unmodified packages and reports which are active', async () => {
    const ctx = await compose()
    const plugins: Record<string, unknown> = {
      'time-context': TimeContext,
      'tool-call-timeout-policy': TimeoutPolicy,
      'tool-todo': ToolTodo,
      'plan-mode': PlanMode,
      'repeat-tool-reminder': RepeatToolReminder,
      'agent-instructions': AgentInstructions,
    }
    const fibers: Record<string, { state: number }> = {}
    for (const [name, mod] of Object.entries(plugins)) {
      try {
        const m = mod as { default?: unknown; apply?: unknown }
        const plugin = m.apply === undefined && m.default !== undefined ? m.default : m
        const configs: Record<string, unknown> = { 'tool-todo': { allowParallelInProgress: true }, 'plan-mode': { section: 'You are in plan mode.' } }
        fibers[name] = await ctx.plugin(plugin as never, (configs[name] ?? {}) as never) as never
      } catch (error) {
        console.log(`load error ${name}:`, String(error))
      }
    }
    const states = Object.fromEntries(Object.entries(fibers).map(([k, f]) => [k, STATE[f.state]]))
    console.log('plugin states:', states)

    let handle: AgentHandle | undefined
    await ctx.plugin(Object.assign(async (owner: Context) => {
      handle = await owner.agents.create({ sessionId: brandString<SessionId>('s1'), agentOptions: { provider: 'atomcode', model: 'shadow' } })
    }, { inject: ['agents'] }))
    const agent = handle!.agent

    console.log('tools:', ctx.tools.getAll(agent).map((s: { name: string }) => s.name))
    console.log('commands:', ctx.commands.list(agent).map((c: { name: string }) => c.name))
    const prompt = await ctx.systemPrompt.assemble({ agent, scope: agent })
    console.log('prompt sections:', prompt.sections.map((s: { name: string }) => s.name))

    const signal = new AbortController().signal
    const user = createUserMessage({ content: [{ type: 'text', text: 'hi' }], source: { kind: 'user' } })
    agent.session.append('turn/start', { turn: 1 })
    const decision = await agentEvents(ctx, agent).waterfall(
      'agent/pre-step',
      { messages: [user], turn: 1, step: 1, signal, modelSelection: { provider: 'atomcode', model: 'shadow' } },
      () => Promise.resolve({ kind: 'enter', messages: [user] }),
    )
    console.log('pre-step messages:', JSON.stringify(decision).slice(0, 600))

    // Execute the real todo tool through the shadow agent.
    const todoName = ctx.tools.getAll(agent).map((s: { name: string }) => s.name).find((n: string) => n.includes('todo'))
    expect(states).toEqual({
      'time-context': 'ACTIVE', 'tool-call-timeout-policy': 'ACTIVE', 'tool-todo': 'ACTIVE',
      'plan-mode': 'ACTIVE', 'repeat-tool-reminder': 'ACTIVE', 'agent-instructions': 'PENDING',
    })
    // Plan mode offers exit_plan_mode to an agent only while that agent is planning.
    expect(ctx.tools.getAll(agent).map((s: { name: string }) => s.name).sort()).toEqual(['todo_write'])
    expect(ctx.commands.list(agent).map((c: { name: string }) => c.name)).toEqual(['plan'])
    expect(JSON.stringify(decision)).toContain('Time sampled while preparing turn 1, step 1')
    expect(todoName).toBe('todo_write')
    {
      const call = { type: 'tool_call', id: brandString<ToolCallId>('t1'), name: todoName, arguments: JSON.stringify({ todos: [{ content: 'write spike', status: 'in_progress' }] }) } as never
      const r = await ctx.tools.execute({ calls: [call], signal, agent })
      console.log('todo result:', JSON.stringify(r.results[0]).slice(0, 400))
    }
    console.log('session types:', agent.session.snapshotEvents().map((e: { type: string }) => e.type))
    expect(agent.session.snapshotEvents().map((e: { type: string }) => e.type)).toEqual(['turn/start', 'todo/write'])
    await handle!.dispose()
  })
})
