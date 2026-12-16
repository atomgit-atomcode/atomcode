// Standalone runtime regression fixture. Runs on the system Node without DSH packages.
import { readFileSync, writeFileSync } from 'node:fs'
import { createInterface } from 'node:readline'

const mode = readFileSync(new URL('./mode', import.meta.url), 'utf8')
let boot = true
createInterface({ input: process.stdin }).on('line', line => {
  const { id, method } = JSON.parse(line)
  if (!id) return
  const reply = fields => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...fields }) + '\n')
  if (method === 'initialize') {
    if (mode === 'slow-start') return
    if (mode === 'bad-start') return reply({ error: { code: -32000, message: 'unsupported test runtime' } })
    return reply({ result: { bridgeProtocol: 1, capabilities: ['tools.standalone', 'tools.instance-bound', 'tools.prepare'] } })
  }
  if (method === 'tools/resolve') {
    if (!boot) {
      writeFileSync(new URL('./resolved-at-step', import.meta.url), mode)
      if (mode === 'exit') process.exit(19)
      if (mode === 'hang') return
      return reply({ error: { code: -32000, message: 'step selection failed' } })
    }
    boot = false
    return reply({ result: { toolSetId: 1, tools: [{ toolInstanceId: 1, name: 'dsh_probe', description: 'probe', parameters: { type: 'object' } }] } })
  }
  reply({ result: null })
})
