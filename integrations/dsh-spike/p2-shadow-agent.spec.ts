// Premise 2: a "shadow agent" — a real dsh Agent identity that never runs
// dsh's loop. atomcode owns the turn; the sidecar only (a) mirrors atomcode's
// facts into the dsh Session and (b) dispatches agent/* hooks itself.
import { describe, expect, it } from 'vitest'
import { Context } from '@deepseek-ai/cordis'
import { brandString } from '@deepseek-ai/dsh-brand'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import LlmRuntime, { createMessage, createUserMessage, type ToolCallId } from '@deepseek-ai/dsh-llm'
import SessionStore from '@deepseek-ai/dsh-session-store'
import type { SessionId } from '@deepseek-ai/dsh-session'
import SessionProjectionRegistry from '@deepseek-ai/dsh-session-projection'
import AgentRegistry, { agentEvents, type Agent, type AgentHandle } from '@deepseek-ai/dsh-agent'
import AgentLoop from '@deepseek-ai/dsh-agent-loop'
import ToolRuntime, { defineTool } from '@deepseek-ai/dsh-tools'
import * as NativeToolRegistry from '@deepseek-ai/dsh-tool-registry-native'
import CommandRuntime from '@deepseek-ai/dsh-commands'
import { ShadowSessionData } from './sidecar/session-data.mjs'

const seen: string[] = []

// A third-party plugin touching the agent-facing surface.
const observer = {
  name: 'dsh-observer',
  inject: ['agents', 'commands'],
  apply(ctx: Context) {
    ctx.on('agent/created', ({ agent }) => { seen.push(`created:${agent.session.id}`); return undefined })
    ctx.on('agent/pre-step', async (payload, next) => {
      seen.push(`pre-step:${payload.turn}.${payload.step}:${payload.messages.length}`)
      const decision = await next()
      if (decision.kind !== 'enter') return decision
      const note = createUserMessage({ content: [{ type: 'text', text: '[observer] remember the tests' }], source: { kind: 'user' } })
      return { ...decision, messages: [...decision.messages, note] }
    })
    ctx.on('agent/turn-stopping', ({ turn }) => { seen.push(`turn-stopping:${turn}`) })
    ctx.on('session/event', (_session, event) => { seen.push(`session:${event.type}`) })
    ctx.commands.register({
      name: 'hello',
      description: 'Say hello',
      handler: (inv) => ({ kind: 'success', text: `hello from dsh (${inv.args ?? ''})` }),
    })
  },
}

async function compose() {
  const ctx = new Context()
  await ctx.plugin(ShadowSessionData)
  await ctx.plugin(SystemPrompt)
  await ctx.plugin(LlmRuntime) // registry only: no adapter is registered
  await ctx.plugin(SessionStore)
  await ctx.plugin(SessionProjectionRegistry)
  await ctx.plugin(AgentRegistry)
  await ctx.plugin(ToolRuntime)
  await ctx.plugin(NativeToolRegistry)
  await ctx.plugin(AgentLoop)
  await ctx.plugin(CommandRuntime)
  return ctx
}

async function createShadow(ctx: Context, id: string): Promise<AgentHandle> {
  let handle: AgentHandle | undefined
  await ctx.plugin(Object.assign(async (owner: Context) => {
    handle = await owner.agents.create({
      sessionId: brandString<SessionId>(id),
      agentOptions: { provider: 'atomcode', model: 'shadow' },
      setup(agentCtx) {
        // Agent-scoped tool: only this agent sees it.
        agentCtx.tools.register(defineTool({
          name: 'scoped_echo',
          description: 'echo',
          parameters: { text: { type: 'string' } },
          output: { schema: { type: 'string' }, render: (_a, v) => [{ type: 'text', text: v }] },
          async execute(args) { return `scoped:${args.text ?? ''}` },
        }))
      },
    })
  }, { inject: ['agents'] }))
  return handle!
}

describe('premise 2: shadow agent over the real AgentLoop factory', () => {
  it('creates an agent, mirrors facts, dispatches hooks, runs commands and scoped tools — and the loop never runs', async () => {
    seen.length = 0
    const ctx = await compose()
    await ctx.plugin(observer)
    const handle = await createShadow(ctx, 'atomcode-session-1')
    const agent: Agent = handle.agent
    expect(seen).toContain('created:atomcode-session-1')
    console.log('status after create:', JSON.stringify(agent.status))

    // (a) mirror one atomcode turn into the dsh Session.
    const user = createUserMessage({ content: [{ type: 'text', text: 'fix the build' }], source: { kind: 'user' } })
    const signal = new AbortController().signal
    agent.session.append('turn/start', { turn: 1 })

    // (b) atomcode's pre-step seam → dsh agent/pre-step waterfall.
    const decision = await agentEvents(ctx, agent).waterfall(
      'agent/pre-step',
      { messages: [user], turn: 1, step: 1, signal, modelSelection: { provider: 'atomcode', model: 'shadow' } },
      () => Promise.resolve({ kind: 'enter', messages: [user] }),
    )
    console.log('pre-step decision:', JSON.stringify(decision))
    expect(decision.kind).toBe('enter')
    expect(JSON.stringify(decision)).toContain('[observer] remember the tests')

    agent.session.append('user/message', user, { surfaceOp: 'append' })
    agent.session.append('step/start', { turn: 1, step: 1 })
    agent.session.append('assistant/message', {
      turn: 1, step: 1, stream: [],
      message: createMessage({ role: 'assistant', content: [{ type: 'text', text: 'done' }], source: { kind: 'model', provider: 'atomcode', model: 'shadow' } }),
    }, { surfaceOp: 'append' })
    agent.session.append('step/end', { turn: 1, step: 1 })
    await agentEvents(ctx, agent).serial('agent/turn-stopping', { turn: 1, signal })
    agent.session.append('turn/end', { turn: 1, reason: { kind: 'completed' } })

    // Agent-scoped tool, executed with the agent as scope.
    const call = { type: 'tool_call', id: brandString<ToolCallId>('t1'), name: 'scoped_echo', arguments: JSON.stringify({ text: 'x' }) } as never
    const scoped = await ctx.tools.execute({ calls: [call], signal, agent })
    console.log('scoped tool:', JSON.stringify(scoped.results[0]))
    expect(JSON.stringify(scoped)).toContain('scoped:x')
    // ...and invisible without the agent.
    expect(ctx.tools.getAll().map((s: { name: string }) => s.name)).not.toContain('scoped_echo')

    // A dsh slash command through the shadow agent.
    const listed = ctx.commands.list(agent).map((c: { name: string }) => c.name)
    console.log('commands:', listed)
    const ran = await ctx.commands.execute(agent, '/hello world', [], signal)
    console.log('command:', JSON.stringify(ran))
    expect(JSON.stringify(ran)).toContain('hello from dsh')

    console.log('derived messages:', agent.session.deriveMessages().map(m => m.role))
    console.log('seen:', seen)
    console.log('session event types:', agent.session.snapshotEvents().map((e: { type: string }) => e.type))
    // The dsh loop must never have produced a step of its own.
    expect(agent.status).toBe('idle')
    expect(seen).toEqual([
      'created:atomcode-session-1', 'session:turn/start', 'pre-step:1.1:1', 'session:user/message',
      'session:step/start', 'session:assistant/message', 'session:step/end', 'turn-stopping:1',
      'session:turn/end', 'session:command/run', 'session:command/done',
    ])
    // Exactly the one step atomcode mirrored; the dsh loop added none.
    const types = agent.session.snapshotEvents().map((e: { type: string }) => e.type)
    expect(types.filter((t: string) => t === 'step/start')).toHaveLength(1)
    expect(types).not.toContain('request/header')
    await handle.dispose()
  })
})
