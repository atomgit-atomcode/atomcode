// Exercise profile loading and route response frames across the real stdio boundary.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {mkdtemp, mkdir, writeFile, rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join, resolve} from 'node:path'
import {connect} from './sidecar/rpc.mjs'

const profile = await mkdtemp(join(tmpdir(),'dsh-route-profile-'))
const names = ['first-browser','second-browser']
let child, peer
try {
  await writeFile(join(profile,'package.json'),JSON.stringify({dsh:{profile:{bundles:names}}}))
  for (const name of names) {
    const dir = join(profile,'node_modules',name)
    await mkdir(dir,{recursive:true})
    await writeFile(join(dir,'package.json'),JSON.stringify({name,type:'module',main:'./index.js',dsh:{bundle:{patch:'./rows.yml'},client:{platform:'web'}}}))
    await writeFile(join(dir,'rows.yml'),'- insert:\n    - id: '+name+'\n      name: '+name+'\n')
    // The first plugin imports a peer from the pinned host. The second has
    // installed its own implementation, which retains normal Node resolution.
    if (name === names[1]) {
      const dependency = join(dir,'node_modules/@deepseek-ai/dsh-credentials')
      await mkdir(dependency,{recursive:true})
      await writeFile(join(dependency,'package.json'),JSON.stringify({type:'module',exports:'./index.js'}))
      await writeFile(join(dependency,'index.js'),"export const credentialRef = key => 'local:'+key")
    }
    await writeFile(join(dir,'index.js'),`import {credentialRef} from '@deepseek-ai/dsh-credentials'
      export const inject = ['webServer','connection']
      export function apply(ctx) {
        let closed = false
        ctx.connection.fetch.register({path:'/api/identity',methods:['GET'],requestBody:'buffered',
          async fetch() { return new Response(${JSON.stringify(name)}) }})
        ctx.webServer.register({kind:'prefix',path:${JSON.stringify(name === names[0] ? '/api' : '/api/custom')},handler(req,res) {
          if (req.url === '/api/events') {
            res.once('close',() => {closed = true})
            res.write('ready')
          } else {
            res.setHeader('set-cookie','must-stay-private=1')
            res.end(JSON.stringify([THIS_PACKAGE,closed,credentialRef('FIXTURE_KEY')]))
          }
        }})
      }`.replace('THIS_PACKAGE',JSON.stringify(name)))
  }
  child = spawn(process.execPath,[resolve(process.argv[2])],{stdio:['pipe','pipe','inherit']})
  const frames = new Map()
  const ready = Promise.withResolvers()
  peer = connect(child.stdout,child.stdin, async (method,frame) => {
    assert.equal(method,'browser/response')
    assert.ok(frames.has(frame.exchangeId))
    frames.get(frame.exchangeId).push(frame)
    if (frame.exchangeId === 'stream' && frame.data) ready.resolve()
  })
  const deadline = AbortSignal.timeout(10000)
  const webRouteDigests = Object.fromEntries(names.map(name => [name,name+'-revision']))
  const init = await peer.request('initialize',{bridgeProtocol:1,profileDir:profile,trustedBundles:names,
    shadowSession:'lead',webRouteDigests},deadline)
  assert.ok(init.capabilities.includes('browser.routes'))
  for (const name of names) assert.equal(init.profile.rows.find(row => row.packageName === name)?.state,'active',JSON.stringify(init))
  const options = {session:'lead',packageName:names[0],digest:webRouteDigests[names[0]],method:'GET',path:'/api'}
  const call = (exchangeId, overrides={}, signal=deadline) => {
    frames.set(exchangeId,[])
    return peer.request('browser/exchange',{...options,...overrides,exchangeId},signal,{waitForCancellation:true})
  }
  const stop = new AbortController()
  const stream = call('stream',{path:'/api/events'},AbortSignal.any([deadline,stop.signal]))
  const cancelled = assert.rejects(stream)
  await Promise.race([ready.promise,stream])
  stop.abort()
  await cancelled
  for (const [i,name] of names.entries()) {
    await call(name,{packageName:name,digest:webRouteDigests[name],path:'/api/custom'})
    const [head,body] = frames.get(name)
    assert.equal(head.status,200)
    assert.ok(!head.headers.some(([key]) => key === 'set-cookie'))
    assert.deepEqual(JSON.parse(Buffer.from(body.data,'base64')), [name,i===0,i===0 ? 'FIXTURE_KEY' : 'local:FIXTURE_KEY'])
  }
  await call('identity',{packageName:names[1],digest:webRouteDigests[names[1]],path:'/api/identity'})
  const [identityHead,identityBody] = frames.get('identity')
  assert.equal(identityHead.status,200)
  assert.equal(Buffer.from(identityBody.data,'base64').toString(),names[1])
  for (const overrides of [{session:'another'}, {digest:'stale'}, {packageName:'other'},
    {path:'//elsewhere.invalid/'}, {headers:{authorization:'private'}}]) {
    await assert.rejects(call('denied',overrides))
    assert.deepEqual(frames.get('denied'),[])
  }
  console.log('Installed package routes isolated, streamed and cancelled across stdio.')
} finally {
  peer?.close()
  child?.kill()
  await rm(profile,{recursive:true,force:true})
}

// An original package can import the host's library exports before Cordis
// decides whether its injected services are available.
if (process.env.DSH_PET_PROFILE) {
  const {realpath,readFile} = await import('node:fs/promises')
  const profileDir = await realpath(process.env.DSH_PET_PROFILE)
  const entry = await realpath(process.argv[2])
  const manifest = JSON.parse(await readFile(join(profileDir,'node_modules/dsh-pet/package.json')))
  assert.equal(manifest.version,'0.4.9')
  const credentialDir = await realpath(await mkdtemp(join(tmpdir(),'dsh-pet-credentials-')))
  try {
    for (const flags of [[],['--permission','--allow-fs-read='+resolve(entry,'../..'),'--allow-fs-read='+profileDir,
      '--allow-fs-read='+credentialDir,'--allow-fs-write='+credentialDir,'--allow-fs-write='+join(profileDir,'.cordis')]]) {
      const processHost = spawn(process.execPath,[...flags,entry],{stdio:['pipe','pipe','inherit']})
      const rpc = connect(processHost.stdout,processHost.stdin,method => { throw Error('Unexpected request: '+method) })
      try {
        const status = await rpc.request('initialize',{bridgeProtocol:1,profileDir,credentialDir,trustedBundles:['dsh-pet'],commandCatalog:true,
          shadowSession:'lead',defaultModel:{provider:'fixture',model:'fixture'},webRouteDigests:{'dsh-pet':'fixture-revision'}},AbortSignal.timeout(15000))
        assert.deepEqual(status.profile.rejected,[])
        const row = status.profile.rows.find(item => item.packageName === 'dsh-pet')
        assert.equal(row?.state,'pending',JSON.stringify(status.profile))
        assert.deepEqual(row.missing,['llm'])
      } finally { rpc.close(); processHost.kill() }
    }
  } finally { await rm(credentialDir,{recursive:true,force:true}) }
  console.log('Published dsh-pet host entry loaded with Node permissions on and off; pending services identified.')
}
