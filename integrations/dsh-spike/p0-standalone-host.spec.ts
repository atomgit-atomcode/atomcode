// Run inside the pinned DSH checkout with sidecar/tools.mjs next to this spec.
import { expect, it } from 'vitest'
import { createToolHost } from './sidecar/tools.mjs'

it('executes a standalone DSH tool from its admitted set and rejects released sets', async () => {
  const dispatch = await createToolHost()
  const signal = new AbortController().signal
  const selection = await dispatch('tools/resolve', { modelSelection: { provider: 'atomcode', model: 'test' } }, signal)
  expect(selection.tools.map((tool: { name: string }) => tool.name)).toEqual(['dsh_greet'])
  const call = { toolSetId: selection.toolSetId, callId: 'call-1', name: 'dsh_greet', arguments: { name: 'Ada' } }
  const result = await dispatch('tool/execute', call, signal)
  expect(JSON.stringify(result)).toContain('Hello, Ada!')
  await dispatch('tools/release', selection, signal)
  await expect(dispatch('tool/execute', call, signal)).rejects.toThrow('Expired')
})
