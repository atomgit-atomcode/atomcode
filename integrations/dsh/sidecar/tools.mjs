import { Context } from '@deepseek-ai/cordis'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import Tools, { defineTool } from '@deepseek-ai/dsh-tools'
import * as NativeExecutor from '@deepseek-ai/dsh-tool-executor-native'

// P0 has one known, stateless plugin. No user code or session services are loaded.
export async function createToolHost() {
  const ctx = new Context()
  await ctx.plugin(SystemPrompt)
  await ctx.plugin(Tools)
  await ctx.plugin(NativeExecutor)
  await ctx.plugin({
    name: 'atomcode-greet',
    inject: ['tools'],
    apply(owner) {
      owner.tools.register(defineTool({
        name: 'dsh_greet',
        description: 'Greet a person by name.',
        parameters: { name: { type: 'string', required: true, description: 'Person to greet' } },
        output: { schema: { type: 'string' }, render: (_, text) => [{ type: 'text', text }] },
        async execute({ name }) { return 'Hello, ' + name + '!' },
      }))
    },
  })

  let nextSet = 0
  const sets = new Map()
  return async function dispatch(method, params, signal) {
    switch (method) {
      case 'initialize':
        if (params.bridgeProtocol !== 1) throw new Error('Unsupported DSH bridge protocol')
        return { bridgeProtocol: 1, capabilities: ['tools.standalone'] }
      case 'tools/resolve': {
        // Global tools only; P0 never supplies a live DSH agent.
        const selection = await ctx.tools.resolve({ agent: undefined, modelSelection: params.modelSelection, signal })
        const toolSetId = ++nextSet
        sets.set(toolSetId, selection)
        return { toolSetId, tools: ctx.tools.schemas(undefined, selection) }
      }
      case 'tools/release':
        sets.get(params.toolSetId)?.dispose()
        sets.delete(params.toolSetId)
        return null
      case 'tool/execute': {
        const toolSet = sets.get(params.toolSetId)
        if (!toolSet) throw new Error('Expired DSH tool selection')
        const batch = await ctx.tools.execute({ signal, toolSet, calls: [{
          type: 'tool_call', id: params.callId, name: params.name, arguments: JSON.stringify(params.arguments),
        }] })
        return batch.results[0]
      }
      default:
        throw new Error('Unknown DSH bridge method: ' + method)
    }
  }
}
