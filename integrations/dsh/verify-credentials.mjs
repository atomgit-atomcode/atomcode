// Real Loader rows and separate Node processes exercise attribution and persistence.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {once} from 'node:events'
import {mkdtemp,mkdir,realpath,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join,resolve} from 'node:path'
import {connect} from './sidecar/rpc.mjs'

const entry = await realpath(process.argv[2])
const root = await realpath(await mkdtemp(join(tmpdir(),'dsh-credential-check-')))
const profileDir = join(root,'profile')
const credentialDir = join(root,'credentials')
const names = ['credential-first','credential-second']
try {
  await mkdir(join(profileDir,'.cordis'),{recursive:true})
  await mkdir(credentialDir,{mode:0o700})
  await writeFile(join(profileDir,'package.json'),JSON.stringify({dsh:{profile:{bundles:names}}}))
  for (const name of names) {
    const dir = join(profileDir,'node_modules',name)
    await mkdir(dir,{recursive:true})
    await writeFile(join(dir,'package.json'),JSON.stringify({name,type:'module',main:'./index.js',dsh:{bundle:{patch:'./rows.yml'}}}))
    await writeFile(join(dir,'rows.yml'),'- insert:\n    - id: '+name+'\n      name: '+name+'\n')
    await writeFile(join(dir,'index.js'),`import assert from 'node:assert/strict'
      export const inject = ['credentials']
      async function verify(ctx) {
        const ref = 'ATOMCODE_TEST_PLUGIN_SECRET'
        const expected = ${JSON.stringify(name)} + '-fixture-value'
        const stored = await ctx.credentials.resolve(ref)
        if (process.env.DSH_CREDENTIAL_TEST_PHASE === 'read') {
          assert.equal(stored?.value,expected)
          await ctx.credentials.unset(ref)
        } else {
          assert.equal(stored,undefined)
          await ctx.credentials.set(ref,expected)
          assert.equal((await ctx.credentials.resolve(ref))?.value,expected)
        }
      }
      export async function apply(ctx) {
        try { await verify(ctx) } catch (error) {
          console.error('Credential fixture failed',process.platform,process.env.DSH_CREDENTIAL_TEST_PHASE,error)
          throw error
        }
      }`)
  }
  for (const permission of [false,true]) {
    const flags = permission ? ['--permission','--allow-fs-read='+resolve(entry,'../..'),'--allow-fs-read='+profileDir,
      '--allow-fs-write='+join(profileDir,'.cordis'),'--allow-fs-read='+credentialDir,'--allow-fs-write='+credentialDir] : []
    for (const phase of ['write','read']) {
      const child = spawn(process.execPath,[...flags,entry],{stdio:['pipe','pipe','inherit'],
        env:{...process.env,DSH_CREDENTIAL_TEST_PHASE:phase,ATOMCODE_TEST_PLUGIN_SECRET:'unrelated-host-fixture'}})
      const exited = once(child,'exit')
      const rpc = connect(child.stdout,child.stdin,method => {throw Error('Unexpected callback '+method)})
      try {
        const status = await rpc.request('initialize',{bridgeProtocol:1,profileDir,credentialDir,trustedBundles:names},AbortSignal.timeout(15000))
        assert.deepEqual(status.profile.rejected,[])
        assert.deepEqual(status.profile.rows.map(row => [row.packageName,row.state]).sort(),
          names.map(name => [name,'active']),JSON.stringify({permission,phase,profile:status.profile}))
        assert.ok(!JSON.stringify(status).includes('fixture-value'))
      } finally { rpc.close(); child.kill(); await exited }
    }
  }
  console.log('Package credential isolation and persistence verified across four sidecar processes.')
} finally { await rm(root,{recursive:true,force:true}) }
