// Install real registry packages via the native executable in a disposable profile.
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {access,cp,mkdtemp,readFile,rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {delimiter,join,resolve} from 'node:path'
import {promisify} from 'node:util'

const binary = resolve(process.env.ATOMCODE_BIN)
const dist = resolve(process.env.DSH_P0_DIST)
const pin = (await readFile(new URL('./runtime-tar.sha256',import.meta.url),'utf8')).trim()
const run = promisify(execFile)
const root = await mkdtemp(join(tmpdir(),'dsh install '))
const home = join(root,'product')
const env = {...process.env,ATOMCODE_HOME:home}
const pkg = 'dsh:dsh-integrations-plugin'
const plugin = async (...args) => (await run(binary,['--no-telemetry','plugin',...args],
  {env,cwd:root,timeout:120000})).stdout
const json = async path => JSON.parse(await readFile(join(home,path),'utf8'))
try {
  if (process.env.DSH_TEST_PNPM_PREFIX) {
    // npm creates a .cmd launcher on Windows. Put that directory ahead of
    // any standalone pnpm installation, including on case-insensitive PATH.
    const bin = join(resolve(process.env.DSH_TEST_PNPM_PREFIX),'node_modules','.bin')
    await access(join(bin,process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm'))
    const key = process.platform === 'win32'
      ? Object.keys(env).find(name => name.toUpperCase() === 'PATH') ?? 'PATH' : 'PATH'
    env[key] = bin + delimiter + (env[key] ?? '')
  }
  await cp(dist,join(home,'dsh/runtime/0.2.2-rc.3',pin),{recursive:true})
  await plugin('install',pkg+'@0.3.1')
  assert.ok((await plugin('list')).includes(pkg+'  requires trust'))
  await plugin('trust',pkg)
  assert.ok((await plugin('list')).includes(pkg+'  trusted'))
  await plugin('install','dsh:dsh-devkit-plugin@0.3.0')
  assert.ok((await plugin('list')).includes(pkg+'  trusted'))
  await plugin('uninstall','dsh:dsh-devkit-plugin')
  assert.ok((await plugin('list')).includes(pkg+'  trusted'))
  await plugin('uninstall',pkg)
  const profile = await json('dsh/profiles/atomcode/package.json')
  assert.deepEqual(profile.dsh.profile.bundles,[])
  assert.equal(profile.dependencies?.['dsh-integrations-plugin'],undefined)
  assert.equal((await json('plugins/hook_trust.json'))[pkg],undefined)
  console.log('Registry install, version trust, independent package updates and uninstall passed on '+process.platform+'.')
} finally {
  await rm(root,{recursive:true,force:true,maxRetries:4})
}
