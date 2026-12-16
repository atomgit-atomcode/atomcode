// Run with Node 24, a built production sidecar, and an npm prefix containing the certified release.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { connect } from './sidecar/rpc.mjs'

const [entry, prefix, mode] = process.argv.slice(2)
assert.ok(mode === undefined || mode === '--permission')
const home = mkdtempSync(join(realpathSync(tmpdir()), 'atomcode-pre-step-'))
const profile = join(home,'profile')
let child, peer
try {
  const bundle = join(profile,'node_modules','clock-bundle')
  mkdirSync(bundle,{recursive:true})
  symlinkSync(resolve(prefix,'node_modules','@deepseek-ai'), join(profile,'node_modules','@deepseek-ai'),'dir')
  writeFileSync(join(profile,'package.json'),JSON.stringify({dsh:{profile:{bundles:['clock-bundle']}}}))
  writeFileSync(join(bundle,'package.json'),JSON.stringify({name:'clock-bundle',main:'index.js',dsh:{bundle:{patch:'./rows.yml'}}}))
  writeFileSync(join(bundle,'index.js'),'')
  writeFileSync(join(bundle,'rows.yml'),'- insert:\n    - id: clock\n      name: "@deepseek-ai/dsh-time-context"\n      config: { timeZone: UTC }\n')
  const runtime = join(home,'runtime')
  mkdirSync(join(runtime,'lib'),{recursive:true})
  copyFileSync(resolve(entry),join(runtime,'lib/main.mjs'))
  copyFileSync(join(dirname(dirname(resolve(entry))),'package.json'),join(runtime,'package.json'))
  mkdirSync(join(profile,'.cordis'),{recursive:true})
  const flags = mode === '--permission'
    ? ['--permission', '--allow-fs-write=' + join(profile,'.cordis'), ...[runtime,profile,prefix]
        .flatMap(path => [...new Set([resolve(path),realpathSync(path)])])
        .map(path => '--allow-fs-read=' + path)]
    : []
  child = spawn(process.execPath,[...flags,join(runtime,'lib/main.mjs')],{stdio:['pipe','pipe','inherit']})
  peer = connect(child.stdout,child.stdin, async method => {
    if (method === 'fact/open') return {seed:[],resume:false,shadowEpoch:'test'}
    throw new Error('Unexpected callback '+method)
  })
  const call = (method,params) => peer.request(method,params,AbortSignal.timeout(5000))
  const init = await call('initialize',{bridgeProtocol:1,profileDir:profile,trustedBundles:['clock-bundle'],shadowSession:'lead'})
  assert.ok(init.capabilities.includes("agent.pre-step"), JSON.stringify(init.profile))
  assert.deepEqual(init.profile.rejected,[])
  assert.equal(init.profile.rows.find(row => row.id === 'clock')?.state,'active')
  await call('agent/attach',{})
  const step = {session:'lead',turn:1,step:1,modelSelection:{provider:'host',model:'model'},messages:[]}
  const result = await call('agent/preStep',step)
  assert.equal(result.kind,'enter')
  assert.equal(result.appended.length,1)
  const [message] = result.appended
  assert.equal(message.role,'user')
  assert.equal(message.source.kind,'time-context')
  assert.match(message.content[0].text,/UTC/)
  console.log('Published time-context activated and returned its UTC context over stdio.')
} finally {
  peer?.close()
  child?.kill()
  rmSync(home,{recursive:true,force:true})
}
