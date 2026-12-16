// Premise 1: can a dsh plugin run against only the registry packages,
// without dsh-base and without an agent loop or LLM?
import { describe, expect, it } from 'vitest'
import { Context } from '@deepseek-ai/cordis'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import SessionProjectionRegistry from '@deepseek-ai/dsh-session-projection'
import ToolRuntime, { defineTool } from '@deepseek-ai/dsh-tools'
import * as NativeToolRegistry from '@deepseek-ai/dsh-tool-registry-native'
import { ShadowSessionData } from './sidecar/session-data.mjs'

// A third-party plugin written exactly the way dsh's tutorial says.
const greetPlugin = {
  name: 'dsh-greet',
  inject: ['tools', 'systemPrompt'],
  apply(ctx: Context) {
    ctx.tools.register(defineTool({
      name: 'greet',
      description: 'Greet someone by name.',
      parameters: { name: { type: 'string', required: true, description: 'Who' } },
      output: { schema: { type: 'string' }, render: (_a, v) => [{ type: 'text', text: v }] },
      async execute(args) { return `Hello, ${args.name}!` },
    }))
    ctx.systemPrompt.section({ name: 'greet-hint', order: 900, text: 'Be polite when greeting.' })
  },
}

// A guard plugin: denies any call to `greet` whose name is "Mallory".
const guardPlugin = {
  name: 'dsh-guard',
  inject: ['tools'],
  apply(ctx: Context) {
    ctx.on('tools/pre-execute', async (exec, next) => {
      const args = exec.arguments as { name?: string }
      if (args?.name === 'Mallory') return { kind: 'deny', reason: 'blocked by guard' }
      return next()
    })
  },
}

// A plugin that needs a service atomcode would not serve in the first phase.
let llmPluginApplied = false
const needsLlm = {
  name: 'dsh-needs-llm',
  inject: ['llm'],
  apply() { llmPluginApplied = true },
}

async function compose() {
  const ctx = new Context()
  await ctx.plugin(ShadowSessionData)
  await ctx.plugin(SessionProjectionRegistry)
  await ctx.plugin(SystemPrompt)
  await ctx.plugin(ToolRuntime)
  await ctx.plugin(NativeToolRegistry)
  return ctx
}

function call(id: string, name: string, args: unknown) {
  return { type: 'tool_call', id, name, arguments: JSON.stringify(args) } as never
}

describe('premise 1: registry-only composition', () => {
  it('mirrors a plugin tool, its prompt section, and changes', async () => {
    const ctx = await compose()
    let changes = 0
    ctx.on('tools/change', () => { changes++ })
    const fiber = await ctx.plugin(greetPlugin)

    const schemas = ctx.tools.getAll()
    console.log('schemas:', JSON.stringify(schemas))
    expect(schemas.map((s: { name: string }) => s.name)).toContain('greet')
    expect(changes).toBeGreaterThan(0)

    const assembly = await ctx.systemPrompt.assemble({})
    console.log('assembly keys:', Object.keys(assembly))
    expect(JSON.stringify(assembly)).toContain('Be polite when greeting.')

    // Unloading withdraws the tool (what a sidecar crash / plugin removal must do).
    await fiber.dispose()
    expect(ctx.tools.getAll().map((s: { name: string }) => s.name)).not.toContain('greet')
  })

  it('executes a tool standalone, with no agent, and a guard can deny', async () => {
    const ctx = await compose()
    await ctx.plugin(greetPlugin)
    await ctx.plugin(guardPlugin)
    const signal = new AbortController().signal
    const ok = await ctx.tools.execute({ calls: [call('c1', 'greet', { name: 'Ada' })], signal })
    console.log('ok result:', JSON.stringify(ok))
    expect(JSON.stringify(ok)).toContain('Hello, Ada!')
    const denied = await ctx.tools.execute({ calls: [call('c2', 'greet', { name: 'Mallory' })], signal })
    console.log('denied result:', JSON.stringify(denied))
    expect(JSON.stringify(denied)).toContain('blocked by guard')
  })

  it('a plugin injecting an unserved service stays pending instead of failing', async () => {
    const ctx = await compose()
    const fiber = await ctx.plugin(needsLlm)
    expect(llmPluginApplied).toBe(false)
    console.log('pending fiber state:', (fiber as unknown as { state?: unknown }).state)
  })
})
