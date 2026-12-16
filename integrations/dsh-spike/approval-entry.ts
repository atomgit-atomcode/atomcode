// Test bundle entry: exercise a real DSH policy on the production sidecar dispatcher.
import { appendFileSync } from 'node:fs'
import { Console } from 'node:console'
import { Context } from '@deepseek-ai/cordis'
import { createToolHost } from './sidecar/tools.mjs'
import { connect } from './sidecar/rpc.mjs'

globalThis.console = new Console(process.stderr)
const ctx = new Context()
const dispatch = await createToolHost(ctx)
ctx.systemPrompt.section({ name: 'approval-guide', order: 500, text: 'Greet the approved recipient.' })
ctx.on('tools/pre-execute', async () => ({ kind: 'ask', reason: 'Confirm greeting' }))
ctx.on('tools/execute', async (_exec, next) => {
  appendFileSync(new URL('./dispatched', import.meta.url), 'dispatch\n')
  return next()
})
connect(process.stdin, process.stdout, dispatch)
