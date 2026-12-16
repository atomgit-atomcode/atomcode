// LocalBashExecutor owns the DSH handle. Only Rust can run the reviewed command.
import {AsyncLocalStorage} from 'node:async_hooks'
import {constants} from 'node:os'
import LocalBashExecutor from '@deepseek-ai/dsh-bash-local'

function outputReader(capacity) {
  let bytes = Buffer.alloc(0)
  let total = 0
  let spillPath
  return {
    publish(stream) {
      bytes = stream.base64 === undefined ? Buffer.from(stream.text) : Buffer.from(stream.base64,'base64')
      total = stream.totalBytes
      spillPath = stream.spillPath
    },
    publishProgress({totalBytes,base64}) {
      // Progress carries only the retained tail of an already released stream.
      // A newer snapshot can subsume earlier ones without shifting any cursor.
      if (!Number.isSafeInteger(totalBytes) || totalBytes <= total || typeof base64 !== 'string') return
      const length = Math.min(totalBytes,capacity)
      if (base64.length !== 4 * Math.ceil(length / 3)) return
      const tail = Buffer.from(base64,'base64')
      if (tail.length !== length) return
      bytes = tail
      total = totalBytes
    },
    readFrom(offset) {
      const first = Math.max(0,total - bytes.length)
      return {text:bytes.subarray(Math.max(0,offset-first)).toString(),nextOffset:total,lossy:offset < first,...(spillPath ? {spillPath} : {})}
    },
  }
}

export async function installShell(local, current, request) {
  const invocation = new AsyncLocalStorage()
  const host = local.isolate('subprocess')
  host.provide('subprocess',{
    spawn(spawnSpec) {
      const run = invocation.getStore()
      if (!run) throw new Error('No native shell execution scope')
      const {owner,spec} = run
      const stop = new AbortController()
      const signal = AbortSignal.any([stop.signal,spawnSpec.signal])
      const stdout = outputReader(spawnSpec.stdio.stdout.maxBytes)
      const stderr = outputReader(spawnSpec.stdio.stderr.maxBytes)
      function onProgress(update) {
        if (signal.aborted || !update) return
        if (update.stream === 'stdout') stdout.publishProgress(update)
        if (update.stream === 'stderr') stderr.publishProgress(update)
      }
      const done = request('shell/run',{session:owner.session,shadowEpoch:owner.epoch,parentCall:owner.parentCall,spec},signal,{waitForCancellation:true,onProgress})
        .then(receipt => {
          run.rangeStopped = Boolean(receipt.cancelled || receipt.aborted || receipt.timedOut)
          if (signal.aborted && !run.rangeStopped) throw new Error('Shell completed while cancellation was in flight; process range unconfirmed')
          if (!signal.aborted && !receipt.cancelled) {
            stdout.publish(receipt.stdout)
            stderr.publish(receipt.stderr)
          }
          if (receipt.cancelled && !signal.aborted) run.hostStop.abort()
          run.timedOut = receipt.timedOut
          run.aborted = receipt.aborted
          const term = Object.entries(constants.signals).find(([,n]) => n === receipt.signalNumber)
          return {exitCode:receipt.exitCode,signal:term?.[0] ?? null}
        })
        .catch(error => {
          if (signal.aborted) run.unconfirmed = error
          throw error
        })
      return {done,collected:{stdout,stderr},terminate:() => stop.abort(),
        async waitForExit(bound) {
          if (bound?.aborted) return false
          const stopped = Promise.withResolvers()
          const abort = () => stopped.resolve(false)
          bound?.addEventListener('abort',abort,{once:true})
          try {
            return await Promise.race([stopped.promise,done.then(() => {
              if (run.rangeStopped) return true
              throw new Error('Process range unconfirmed after normal shell exit')
            })])
          } finally { bound?.removeEventListener('abort',abort) }
        }}
    },
  })
  class HostShell extends LocalBashExecutor {
    resolve(request) {
      return super.resolve({...request,workdir:request.workdir ?? current()?.cwd})
    }
    async execute(spec) {
      const owner = current()
      if (!owner) throw new Error('Shell requires a live AtomCode operation')
      // Capture before the upstream executor combines env maps and discards
      // sandboxPolicy. The native shell has no per-call confinement provider.
      if (spec.sandboxPolicy !== undefined) throw new Error('Explicit shell sandbox policy unavailable')
      const {command,workdir,timeoutMs,onExpiry,stdoutMaxBytes,env,dshEnv,stdin} = spec
      const reviewed = structuredClone({command,workdir,timeoutMs,onExpiry,stdoutMaxBytes,env,dshEnv,stdin})
      const hostStop = new AbortController()
      const signal = AbortSignal.any([owner.signal,hostStop.signal,...(spec.signal ? [spec.signal] : [])])
      const run = {owner,spec:reviewed,hostStop}
      const proc = await invocation.run(run, () => super.execute({...reviewed,signal}))
      const result = proc.result.bind(proc)
      proc.result = async () => {
        const receipt = await result()
        if (run.unconfirmed) throw run.unconfirmed
        if (run.timedOut) return {...receipt,timedOut:true,aborted:false}
        if (run.aborted) return {...receipt,timedOut:false,aborted:true}
        return receipt
      }
      return proc
    }
  }
  await host.plugin(HostShell).await()
}
