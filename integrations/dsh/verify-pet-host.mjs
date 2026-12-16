// Exercise the published pet host with a local plugin-owned model. This does
// not enable calls to the user's configured AtomCode provider.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {once} from 'node:events'
import {mkdtemp,mkdir,cp,realpath,rm,readFile,writeFile} from 'node:fs/promises'
import {join,resolve} from 'node:path'
import {tmpdir} from 'node:os'
import {connect} from './sidecar/rpc.mjs'

const entry = await realpath(process.argv[2])
const root = await realpath(await mkdtemp(join(tmpdir(),'dsh-pet-host-')))
const profileDir = join(root,'profile')
const credentialDir = join(root,'credentials')
const home = join(root,'plugin-home')
const pet = join(profileDir,'node_modules/dsh-pet')
const model = join(profileDir,'node_modules/local-model-fixture')
const reverseModel = process.argv.includes('--reverse-model')
const names = reverseModel ? ['dsh-pet','without-model'] : ['local-model-fixture','dsh-pet']
const binding = {grant:'test-only-model-grant',provider:'fixture',model:'fixture'}
try {
  await Promise.all([mkdir(model,{recursive:true}),mkdir(credentialDir),mkdir(home),mkdir(join(profileDir,'.cordis'),{recursive:true})])
  await mkdir(join(home,'dsh-pet'))
  await writeFile(join(home,'dsh-pet/main-config.jsonc'),JSON.stringify({pets:[{id:'main',whisperEnabled:false,balanceEnabled:false}]}))
  await cp(join(process.env.DSH_PET_PROFILE,'node_modules/dsh-pet'),pet,{recursive:true})
  assert.equal(JSON.parse(await readFile(join(pet,'package.json'))).version,'0.4.9')
  await writeFile(join(profileDir,'package.json'),JSON.stringify({dsh:{profile:{bundles:names}}}))
  if (reverseModel) {
    const probe = join(profileDir,'node_modules/without-model')
    await mkdir(probe)
    await writeFile(join(probe,'package.json'),JSON.stringify({name:'without-model',type:'module',main:'./index.js',dsh:{bundle:{patch:'./rows.yml'}}}))
    await writeFile(join(probe,'rows.yml'),'- insert:\n    - id: without-model\n      name: without-model\n')
    await writeFile(join(probe,'index.js'),"export const inject = ['llm']; export function apply() {}")
  } else {
    await writeFile(join(model,'package.json'),JSON.stringify({name:names[0],type:'module',main:'./index.js',dsh:{bundle:{patch:'./rows.yml'}}}))
    await writeFile(join(model,'rows.yml'),'- insert:\n    - id: local-model-fixture\n      name: local-model-fixture\n')
    await cp(new URL('./fixtures/local-model.mjs',import.meta.url),join(model,'index.js'))
  }
  const child = spawn(process.execPath,['--permission','--allow-fs-read='+resolve(entry,'../..'),
    '--allow-fs-read='+root,'--allow-fs-write='+home,'--allow-fs-write='+credentialDir,
    '--allow-fs-write='+join(profileDir,'.cordis'),entry],{env:{...process.env,DSH_HOME:home},stdio:['pipe','pipe','inherit']})
  const exited = once(child,'exit')
  const frames = []
  const streams = new Map()
  let finished = 0
  const rpc = connect(child.stdout,child.stdin,(method,frame) => {
    if (method === 'browser/response') { frames.push(frame); return null }
    if (!reverseModel || !method.startsWith('llm/')) throw Error('Unexpected callback '+method)
    assert.equal(frame.grant,binding.grant)
    if (method === 'llm/open') {
      const {generation} = frame
      assert.equal(generation.provider,binding.provider)
      assert.equal(generation.model,binding.model)
      assert.equal(generation.sessionId,undefined)
      assert.ok(generation.system)
      assert.ok(generation.messages.some(msg => msg.role === 'user' && JSON.stringify(msg.content).includes('Local fixture greeting')))
      if (generation.messages.some(msg => msg.role === 'user' && JSON.stringify(msg.content).includes('Local followup'))) {
        assert.deepEqual(generation.messages.map(msg => msg.role),['user','assistant','user'])
        assert.ok(JSON.stringify(generation.messages[1].content).includes('Local model fixture reply'))
      }
      assert.ok(!streams.has(frame.call))
      const text = 'Local model fixture reply'
      streams.set(frame.call,[
        {type:'block-start',index:0,blockType:'text'},
        {type:'text-delta',index:0,text},
        {type:'block-end',index:0,block:{type:'text',text}},
        {type:'usage',usage:{inputTokens:12,outputTokens:5,totalTokens:17}},
        {type:'finish',reason:{kind:'stop'}},
      ])
      return null
    }
    if (method === 'llm/close') { streams.delete(frame.call); return null }
    assert.equal(method,'llm/next')
    const chunk = streams.get(frame.call)?.shift()
    assert.ok(chunk)
    if (chunk.type === 'finish') finished++
    return chunk
  })
  try {
    const status = await rpc.request('initialize',{bridgeProtocol:1,profileDir,credentialDir,trustedBundles:names,
      ...(reverseModel ? {modelGrants:{'dsh-pet':binding}} : {}),
      shadowSession:'lead',commandCatalog:true,stepAdmission:true,defaultModel:{provider:'fixture',model:'fixture'},
      webRouteDigests:{'dsh-pet':'revision'}},AbortSignal.timeout(15000))
    assert.deepEqual(status.profile.rejected,[])
    assert.deepEqual(status.profile.rows.map(row => [row.packageName,row.state]).sort(),
      [...names].sort().map(name => [name,name === 'without-model' ? 'pending' : 'active']),JSON.stringify(status.profile))
    if (reverseModel) assert.deepEqual(status.profile.rows.find(row => row.packageName === 'without-model').missing,['llm'])
    async function request(path,payload) {
      frames.length=0
      await rpc.request('browser/exchange',{session:'lead',packageName:'dsh-pet',digest:'revision',method:payload ? 'POST' : 'GET',
        ...(payload ? {body:Buffer.from(JSON.stringify(payload)).toString('base64'),headers:{'content-type':'application/json'}} : {}),
        path:'/dsh-pet-7340/'+path,exchangeId:path},AbortSignal.timeout(15000))
      assert.equal(frames[0]?.status,200)
      return Buffer.concat(frames.filter(row => row.data).map(row => Buffer.from(row.data,'base64')))
    }
    assert.deepEqual(await request('logo'),await readFile(join(pet,'assets/logo.png')))
    const [configured] = JSON.parse(await request('config')).main.pets
    const chatPath = 'chat?surface=any&pet='+encodeURIComponent(configured.id)
    const reply = JSON.parse(await request(chatPath,{text:'Local fixture greeting'}))
    assert.equal(reply.ok,true,JSON.stringify(reply))
    assert.ok(JSON.stringify(reply).includes('Local model fixture reply'),JSON.stringify(reply))
    assert.ok(JSON.stringify(JSON.parse(await request(chatPath)).messages).includes('Local model fixture reply'))
    if (reverseModel) {
      const second = JSON.parse(await request(chatPath,{text:'Local followup'}))
      assert.equal(second.ok,true,JSON.stringify(second))
      assert.equal(finished,2)
      assert.equal(streams.size,0)
    }
    console.log('Published pet host served its assets, called a local model, and returned the reply from chat history.')
  } finally { rpc.close(); child.kill(); await exited }
} finally { await rm(root,{recursive:true,force:true}) }
