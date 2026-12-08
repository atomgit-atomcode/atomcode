// Run inside the pinned DSH checkout with sidecar/tools.mjs next to this spec.
import { expect, it } from 'vitest'
import { createToolHost } from './sidecar/tools.mjs'

it('executes a standalone DSH tool from its admitted set and rejects released sets', async () => {
  const dispatch = await createToolHost()
  const signal = new AbortController().signal
  const selection = await dispatch('tools/resolve', { modelSelection: { provider: 'atomcode', model: 'test' } }, signal)
  expect(selection.tools.map((tool: { name: string }) => tool.name)).toEqual(['dsh_greet'])
  const call = { toolSetId: selection.toolSetId, callId: 'call-1', toolInstanceId: selection.tools[0].toolInstanceId, arguments: { name: 'Ada' } }
  const prepared = await dispatch('tool/prepare', call, signal)
  const result = await dispatch('tool/dispatch', prepared, signal)
  expect(JSON.stringify(result)).toContain('Hello, Ada!')
  await dispatch('tools/release', selection, signal)
  await expect(dispatch('tool/prepare', call, signal)).rejects.toThrow('Expired')
})

it('renders global prompt sections in DSH order and drops a disposed section', async () => {
  const { Context } = await import('@deepseek-ai/cordis')
  const ctx = new Context()
  try {
    const dispatch = await createToolHost(ctx)
    const signal = new AbortController().signal
    ctx.systemPrompt.section({ name: 'second', order: 2, text: 'Second.' })
    const remove = ctx.systemPrompt.section({ name: 'first', order: 1, text: 'First.' })
    expect(await dispatch('prompt/sections', {}, signal)).toBe('First.\n\nSecond.')
    remove()
    expect(await dispatch('prompt/sections', {}, signal)).toBe('Second.')
  } finally {
    await ctx.fiber.dispose()
  }
})
