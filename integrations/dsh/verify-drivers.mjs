// Real headless and ACP sessions against a loopback model that records each request.
import assert from 'node:assert/strict'
import { execFile, spawn } from 'node:child_process'
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { promisify } from 'node:util'

const run = promisify(execFile)
const binary = resolve(process.env.ATOMCODE_BIN)
const dir = await mkdtemp(join(tmpdir(), 'dsh-driver-'))
const home = join(dir, 'product')
const env = {...process.env, ATOMCODE_HOME:home}
const requests = []
const archive = process.env.DSH_RUNTIME_ARCHIVE && await readFile(process.env.DSH_RUNTIME_ARCHIVE)
const downloads = []
const pin = (await readFile(new URL('./runtime-tar.sha256',import.meta.url),'utf8')).trim()
const upstream = (await readFile(new URL('./runtime-version',import.meta.url),'utf8')).trim()
const server = createServer(async (req, res) => {
  if (archive && req.method === 'GET') {
    downloads.push(req.url)
    res.writeHead(200, {'Content-Length':archive.length}).end(archive)
    return
  }
  if (req.method !== 'POST') { res.writeHead(404).end(); return }
  const data = []
  for await (const chunk of req) data.push(chunk)
  const body = JSON.parse(Buffer.concat(data).toString())
  requests.push(body)
  const label = ['Headless','ACP'].find(label => body.messages?.some(message =>
    message.role === 'user' && JSON.stringify(message.content).includes(label + ' driver probe')))
  const call = label && body.tools?.some(tool => tool.function?.name === 'driver_echo') && !body.messages.some(message => message.tool_call_id === 'probe-' + label)
  const delta = call ? {tool_calls:[{index:0, id:'probe-' + label, type:'function',
    function:{name:'driver_echo',arguments:JSON.stringify({label})}}]} : {role:'assistant',content:'DSH driver OK'}
  res.setHeader('Content-Type', 'text/event-stream')
  res.end('data: ' + JSON.stringify({id:'fixture', choices:[{
    index:0, delta, finish_reason:call ? 'tool_calls' : 'stop',
  }]}) + '\n\ndata: [DONE]\n\n')
})
let agent
try {
  await new Promise((ok, fail) => server.once('error', fail).listen(0, '127.0.0.1', ok))
  const profile = join(home, 'dsh/profiles/atomcode')
  const pkg = join(profile, 'node_modules/driver-probe')
  await mkdir(pkg, {recursive:true})
  await mkdir(join(home, 'integrations'), {recursive:true})
  await writeFile(join(home, 'integrations/huaweicloud-attempt'), '')
  const options = {env, cwd:dir, timeout:30000}
  if (archive) {
    env.ATOMCODE_DSH_RUNTIME_BASE = 'http://127.0.0.1:' + server.address().port
    await run(binary,['--no-telemetry','plugin','install-dsh-runtime'],options)
    assert.deepEqual(downloads,['/' + upstream + '-' + pin.slice(0,12) + '/dsh-runtime.tar.gz'])
  } else {
    await cp(process.env.DSH_P0_DIST,join(home,'dsh/runtime',upstream,pin),{recursive:true})
  }
  await writeFile(join(profile,'package.json'), JSON.stringify({dsh:{profile:{bundles:['driver-probe']}}}))
  await writeFile(join(profile,'pnpm-lock.yaml'), "lockfileVersion: '9.0'")
  await writeFile(join(pkg,'package.json'), JSON.stringify({name:'driver-probe', version:'1.0.0', type:'module', main:'./index.js', dsh:{bundle:{patch:'./rows.yml'}}}))
  await writeFile(join(pkg,'rows.yml'), '- insert:\n    - id: driver-probe\n      name: driver-probe\n')
  await writeFile(join(pkg,'index.js'), `
    export const inject = ['systemPrompt','tools']
    export function apply(ctx) {
      ctx.systemPrompt.section({name:'probe',order:500,text:'Published DSH driver section.'})
      ctx.tools.register({
        name:'driver_echo',description:'Return the supplied driver label',
        parameters:{type:'object',properties:{label:{type:'string'}},required:['label']},
        output:{schema:{type:'string'},render:(_,text) => [{type:'text',text}]},
        execute:({label}) => 'DSH tool received ' + label,
      })
    }`)

  await writeFile(join(home,'config.toml'), 'default_provider="fixture"\n[providers.fixture]\ntype="openai"\napi_key="fixture"\nmodel="fixture"\nbase_url="http://127.0.0.1:' + server.address().port + '/v1"\ncontext_window=32000\n')
  await run(binary, ['--dev','--no-telemetry','plugin','trust','dsh:driver-probe'], options)
  function verify(label) {
    const req = requests.find(req => req.tools?.some(({function:tool}) =>
      tool?.name === 'driver_echo' && tool.parameters?.properties?.label?.type === 'string') &&
      req.messages?.some(m => m.role === 'system' && JSON.stringify(m.content).includes('Published DSH driver section.')))
    assert.ok(req, label + ' did not send the DSH schema and loaded prompt')
    assert.ok(requests.some(req => req.messages?.some(m => m.role === 'tool' &&
      m.tool_call_id === 'probe-' + label && JSON.stringify(m.content).includes('DSH tool received ' + label))),
      label + ' did not return the plugin tool result to the model')
    requests.length = 0
  }
  const headless = await run(binary, ['--dev','--no-telemetry','-p','Headless driver probe'], options)
  assert.match(headless.stdout, /DSH driver OK/)
  verify('Headless')
  agent = spawn(binary, ['--dev','--no-telemetry','acp'], {env, cwd:dir, stdio:['pipe','pipe','ignore']})
  const lines = createInterface({input:agent.stdout})[Symbol.asyncIterator]()
  let sequence = 0
  async function request(method, params) {
    const id = ++sequence
    const timer = setTimeout(() => agent.kill(), 30000)
    try {
      agent.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params}) + '\n')
      for (;;) {
        const line = await lines.next()
        assert.ok(!line.done, 'ACP exited during ' + method)
        const reply = JSON.parse(line.value)
        if (reply.id === id && !reply.method) {
          assert.ok(!reply.error, JSON.stringify(reply.error))
          return reply.result
        }
      }
    } finally { clearTimeout(timer) }
  }
  await request('initialize', {protocolVersion:1})
  const {sessionId} = await request('session/new', {cwd:dir, mcpServers:[]})
  const answer = await request('session/prompt', {sessionId, prompt:[{type:'text',text:'ACP driver probe'}]})
  assert.equal(answer.stopReason, 'end_turn')
  verify('ACP')
  if (archive) assert.equal(downloads.length,1,'both drivers must reuse the installed runtime')
  await request('session/close', {sessionId})
} finally {
  if (agent && agent.exitCode === null && agent.signalCode === null) {
    const exited = new Promise(ok => agent.once('exit', ok))
    // EOF lets the ACP host finish shutting down its native runtime and sidecar.
    agent.stdin.end()
    const kill = setTimeout(() => agent.kill(), 5000)
    try { await exited } finally { clearTimeout(kill) }
  }
  await new Promise(ok => server.close(ok))
  await rm(dir, {recursive:true, force:true, maxRetries:8})
}
console.log('Headless and ACP both executed the trusted DSH tool and returned its result to the model.')
