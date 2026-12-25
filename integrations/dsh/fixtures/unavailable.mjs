// Standalone runtime regression fixture. Runs on the system Node without DSH packages.
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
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
    const ready = () => reply({ result: { bridgeProtocol: 1, capabilities: ['tools.standalone', 'tools.instance-bound', 'tools.prepare'] } })
    if (mode !== 'late') return ready()
    // Hold the handshake until the test has looked at the runtime without it.
    const poll = setInterval(() => {
      if (!existsSync(new URL('./release', import.meta.url))) return
      clearInterval(poll)
      ready()
    }, 10)
    return
  }
  if (method === 'tools/resolve') {
    if (!boot && mode !== 'late') {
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
