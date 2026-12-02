// Run on the target OS against an internally built candidate and its release archive.
import {execFileSync} from 'node:child_process'
import {createHash} from 'node:crypto'
import {access, mkdtemp, readFile, rm, stat} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {dirname, join, resolve} from 'node:path'
import {fileURLToPath} from 'node:url'
import {gunzipSync} from 'node:zlib'

const root = fileURLToPath(new URL('../../',import.meta.url))
const scripts = dirname(fileURLToPath(import.meta.url))

async function runCheckout() {
  if (!process.env.ATOMCODE_BIN || !process.env.DSH_RUNTIME_ARCHIVE)
    throw Error('Set ATOMCODE_BIN and DSH_RUNTIME_ARCHIVE to the release candidates')
  const binary = resolve(process.env.ATOMCODE_BIN)
  const metadata = JSON.parse(execFileSync('cargo',['metadata','--locked','--no-deps','--format-version','1'],
    {cwd:root,encoding:'utf8',maxBuffer:8*1024*1024}))
  const expectedVersion = metadata.packages.find(pkg => pkg.name === 'atomcode')?.version
  if (!expectedVersion) throw Error('Missing atomcode package in workspace metadata')
  await verify(binary,expectedVersion,resolve(process.env.DSH_RUNTIME_ARCHIVE),false)
}

export async function runWindowsKit(version) {
  if (process.platform !== 'win32') throw Error('Run this acceptance kit on Windows')
  await verify(join(scripts,`atomcode-v${version}-windows-x64.exe`),version,join(scripts,'dsh-runtime.tar.gz'),true)
}

async function verify(binary,expectedVersion,archive,portable) {
  await access(binary)
  const candidate = execFileSync(binary,['--version'],{encoding:'utf8',timeout:15000}).trim()
  const candidateVersion = candidate.split(/\s+/)[1]
  if (candidateVersion !== expectedVersion)
    throw Error(`Candidate reports "${candidate}", but acceptance expects AtomCode ${expectedVersion}`)
  const pin = (await readFile(new URL('./runtime-tar.sha256',import.meta.url),'utf8')).trim()
  // Use the installer limits so acceptance rejects artifacts users cannot download.
  if ((await stat(archive)).size > 8 * 1024 * 1024) throw Error('Runtime archive exceeds 8 MiB')
  const tar = gunzipSync(await readFile(archive),{maxOutputLength:16 * 1024 * 1024})
  if (createHash('sha256').update(tar).digest('hex') !== pin)
    throw Error('Runtime archive differs from the acceptance pin')
  const dist = await mkdtemp(join(tmpdir(),'atomcode-dsh-release-'))
  const env = {...process.env,ATOMCODE_BIN:binary,DSH_RUNTIME_ARCHIVE:archive,DSH_P0_DIST:dist}
  if (portable) env.ATOMCODE_HOME = join(dist,'qa-product')
  const run = (program,args) => execFileSync(program,args,{cwd:portable ? dist : root,env,stdio:'inherit'})
  try {
    execFileSync('tar',['-xf','-','-C',dist],{input:tar})
    run(process.execPath,[join(scripts,'verify-install.mjs')])
    run(process.execPath,[join(scripts,'verify-drivers.mjs')])
    if (portable) {
      for (const [exe,test,flags] of [
        ['capabilities-tests.exe','windows_batch_cancel_waits_for_both_observed_processes',[]],
        ['coding-tests.exe','dsh_shell_executes_only_reviewed_commands_and_releases_filtered_results',['--ignored']],
      ]) {
        const output = execFileSync(join(scripts,exe),[test,...flags,'--test-threads=1'],{env,cwd:dist,timeout:240000,encoding:'utf8'})
        process.stdout.write(output)
        if (!/test result: ok\. 1 passed; 0 failed/.test(output)) throw Error('Missing native test result for '+test)
      }
    } else {
      if (process.platform === 'win32') {
        run('cargo',['nextest','run','--locked','-p','atomcode-capabilities','--lib','--no-tests','fail','-E',
          'test(windows_batch_cancel_waits_for_both_observed_processes)'])
      }
      run('cargo',['nextest','run','--locked','-p','atomcode-coding','--test','runtime_criteria','--run-ignored','only','--no-tests','fail','-E',
        'test(dsh_shell_executes_only_reviewed_commands_and_releases_filtered_results)'])
    }
    console.log('DSH release checks passed on',process.platform,process.arch,'candidate',candidate,'runtime',pin)
  } finally {
    await rm(dist,{recursive:true,force:true,maxRetries:5})
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await runCheckout()
