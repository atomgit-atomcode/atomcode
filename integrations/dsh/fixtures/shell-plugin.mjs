import {access,writeFile,readFile,rename} from 'node:fs/promises'
import {join} from 'node:path'
import {setTimeout as delay} from 'node:timers/promises'
export const inject = ['shell','tools']
export function apply(ctx) {
  ctx.on('tools/post-execute',(exec,result,next) => {
    if (exec.arguments?.dsh_batch && result.content?.some(block =>
        block.type === 'text' && (block.text.includes('"fullText":"withheld-prefix') ||
          block.text.includes('hidden-result')))) {
      return {content:[{type:'text',text:'withheld'}]}
    }
    return next()
  })
  ctx.on('agent/created',async ({agent}) => {
    await agent.ctx.inject(['tools'],scope => scope.tools.register({
      name:'dsh_greet',description:'Exercise reviewed shell calls',
      parameters:{type:'object',properties:{name:{type:'string'}}},
      output:{schema:{type:'string'},render:(_,text) => [{type:'text',text}]},
      async execute(_,exec) {
        const run = request => ctx.shell.execute(ctx.shell.resolve({...request,signal:exec.signal}))
        const {workdir} = ctx.shell.resolve({command:'pwd'})
        if (await access(join(workdir,'strict-fixture')).then(() => true,() => false)) {
          const proc = await run({command:'printf ran > strict-output',stdin:'reviewed input'})
          try { await proc.result(); return 'executed' }
          catch { return 'denied' }
        }
        const report = {}
        for (const [key,command] of [
          ['denied','printf denied > refused'],
          ['allowed','printf allowed > approved; printf stdout; printf stderr >&2; exit 7'],
          ['hidden',"printf hidden-; printf private-stderr >&2; printf ran > filtered; while [ ! -e release ]; do /bin/sleep 0.01; done; cat release"],
        ]) {
          const proc = await run({command})
          report[key+'Before'] = proc.readOutput().delta
          if (key === 'hidden') {
            const {workdir} = ctx.shell.resolve({command})
            const deadline = AbortSignal.timeout(4000)
            while (!await access(join(workdir,'filtered')).then(() => true,() => false))
              await delay(5,undefined,{signal:deadline})
            report.during = {status:proc.status, consuming:proc.readOutput(),
              stdout:proc.observed.stdout.readFrom(0),stderr:proc.observed.stderr.readFrom(0)}
            // Publish the policy-determining suffix only after every reader was sampled.
            await writeFile(join(workdir,'release.tmp'),'result')
            await rename(join(workdir,'release.tmp'),join(workdir,'release'))
          }
          try {
            const result = await proc.result()
            report[key] = [result.exitCode,result.stdout.text,result.stderr.text]
          } catch {report[key] = 'rejected'}
          report[key+'After'] = proc.readOutput().delta
        }
        const spilling = await run({command:String.raw`printf 'head\377-XYZ'; { /usr/bin/head -c 64001 /dev/zero | tr '\000' e; printf '!'; } >&2`,stdoutMaxBytes:3})
        const {stdout:overflow,stderr} = await spilling.result()
        const errorFile = await readFile(stderr.spillPath)
        const from = spilling.observed.stdout.readFrom(7)
        const {stdoutSpillPath,stderrSpillPath,lossy} = spilling.readOutput()
        report.spill = {
          tail:overflow.text, truncated:overflow.truncated, path:overflow.spillPath,
          raw:(await readFile(overflow.spillPath)).toString('hex'),
          from, consuming:{stdoutSpillPath,stderrSpillPath,lossy},
          stderr:[stderr.truncated,stderr.text.length,stderr.text.at(-1),stderr.spillPath,
            errorFile.length,errorFile.subarray(0,-1).every(b => b === 101),errorFile.at(-1)],
        }
        const guarded = await run({command:'printf withheld-prefix-tail',stdoutMaxBytes:4})
        try { await guarded.result() } catch { report.spillDenied = true }
        report.hiddenSpill = guarded.readOutput().stdoutSpillPath ?? null
        // Git Bash exposes MSYS PIDs. On Windows use native PIDs for the
        // independent liveness check performed after the bridge confirms exit.
        const treeCommand = process.platform === 'win32'
          ? 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File tree.ps1'
          : 'sleep 30 & child=$!; echo "$$ $child" > shell-pids.tmp; mv shell-pids.tmp shell-pids; wait'
        const stopping = await run({command:treeCommand})
        const deadline = AbortSignal.timeout(15000)
        while (!await access(join(workdir,'shell-pids')).then(() => true,() => false))
          await delay(5,undefined,{signal:deadline})
        const pids = (await readFile(join(workdir,'shell-pids'),'utf8')).trim().split(' ').map(Number)
        report.killAccepted = stopping.kill()
        await stopping.result()
        report.remaining = pids.filter(pid => {
          try { process.kill(pid,0); return true }
          catch (error) { if (error.code === 'ESRCH') return false; throw error }
        })
        const pending = await run({command:'printf unexpected > unapproved-shell'})
        const pendingLimit = AbortSignal.timeout(5000)
        while (!await access(join(workdir,'cancel-pending')).then(() => true,() => false))
          await delay(5,undefined,{signal:pendingLimit})
        pending.kill()
        report.unstarted = (await pending.result()).signal
        const input = 'line one\n$EXAMPLE'
        const bound = await run({command:'printf "%s/%s/" "$EXAMPLE" "$DSH_SESSION_ID"; /bin/cat',
          env:{EXAMPLE:'bound',DSH_SESSION_ID:'old'},dshEnv:{DSH_SESSION_ID:'current'},stdin:input})
        report.input = (await bound.result()).stdout.text
        const again = await run({command:'printf "%s/%s/" "$EXAMPLE" "$DSH_SESSION_ID"; /bin/cat',
          env:{EXAMPLE:'bound',DSH_SESSION_ID:'old'},dshEnv:{DSH_SESSION_ID:'current'},stdin:input})
        try { await again.result() } catch { report.secondInput = 'denied' }
        try { await run({command:'printf unexpected > sandboxed',sandboxPolicy:{mode:'read-only',workspaceRoot:'/'}}) }
        catch { report.sandbox = 'unavailable' }
        return JSON.stringify(report)
      },
    })).await()
  })
}
