// Native execution is split at DSH's own prepare/dispatch boundary. Only the
// caller holding the prepared handle can resume a call after host approval.
import { AsyncLocalStorage } from 'node:async_hooks'
import { isDeepStrictEqual } from 'node:util'
import { randomUUID } from 'node:crypto'
import { ToolExecutionPipeline } from '@deepseek-ai/dsh-tools/pipeline'

export function preparedCalls(ctx, policies) {
  const dispatching = new AsyncLocalStorage()
  const preparing = new AsyncLocalStorage()
  const pending = new Map()
  const presentationDecisions = new WeakMap()
  // Wrap the bridge's pipeline at the Cordis dispatch boundary. A plugin can
  // prepend a listener after initialization; it still runs inside this boundary.
  const boundary = ctx.extend({
    async waterfall(subject, event, ...args) {
      if (event === 'tools/post-execute') {
        try {
          const decision = await ctx.waterfall(subject, event, ...args)
          if (presentationDecisions.has(args[0]) && decision.kind !== 'block' && !Object.hasOwn(decision,'content')) {
            presentationDecisions.set(args[0], Object.hasOwn(decision,'value') ? 'reprojected' : 'accepted')
          }
          return decision
        } catch {
          throw new Error('DSH result processing failed; result withheld')
        }
      }
      const review = preparing.getStore()
      const exec = args[0]
      if (event !== 'tools/pre-execute' || !review || review.callId !== exec.callId || review.step !== exec.toolStep) {
        return ctx.waterfall(subject, event, ...args)
      }
      review.entered = true
      for (const key of Object.keys(exec)) {
        if (key !== 'signal') Object.defineProperty(exec, key, { writable: false, configurable: false })
      }
      const decision = await ctx.waterfall(subject, event, ...args)
      if (decision.kind !== 'ask') return decision
      review.ask = { kind: 'ask', reason: decision.displayReason?.en ?? decision.reason }
      // Let the pinned pipeline finish checking its monotonic guards. Rust
      // must settle the recorded ask before dispatch can consume this handle.
      return { kind: 'allow' }
    },
  })
  // Calls resolve against the step their selection declared, like ctx.tools.execute().
  const standalone = new ToolExecutionPipeline(boundary, {
    get(name, scope, step) {
      const entry = ctx.tools.get(name, scope)
      return entry !== undefined && (step?.declares(entry) ?? true) ? entry : undefined
    },
  })

  function discard(id) {
    const entry = pending.get(id)
    if (entry) {
      pending.delete(id)
      entry.controller.abort()
    }
  }

  return {
    async prepare(selected, name, params, signal, native = false) {
      // Executor-owned lookup is the DSH seam for tools whose body lives
      // outside its registry. The reverse call carries only the Rust grant.
      const version = policies.version()
      function checkVersion() {
        if (version !== policies.version()) throw new Error('DSH policy changed since preparation')
      }
      let pipeline = standalone
      if (native) {
        const tool = {
          name,
          output: { schema: { type: 'array' }, render: (_args, content) => content },
          async execute(_args, exec) {
            checkVersion()
            const { grantId, request } = dispatching.getStore()
            const result = await request('tool/runNative', { grantId }, exec.signal)
            if (result.isError) throw new Error(result.content.find(b => b.type === 'text')?.text ?? 'Native tool failed')
            return result.content
          },
        }
        pipeline = new ToolExecutionPipeline(boundary, { get: candidate => candidate === name ? tool : undefined })
      }
      const review = { callId: params.callId, step: selected.selection.step }
      const controller = new AbortController()
      const definition = !native && selected.selection.get(name)
      // These callbacks can independently rewrite content before or after the
      // post decision, without recomputing metadata for that content.
      const supportsPresentation = definition && !definition.projectContent && !definition.finalizeContent
      const prepared = await preparing.run(review, () => pipeline.prepare({
        name, callId: params.callId, arguments: params.arguments,
        toolStep: selected.selection.step, agent: selected.agent, signal: AbortSignal.any([signal, controller.signal]),
      }))
      if (prepared.kind !== 'dispatch') {
        const result = await pipeline.complete(prepared.exec, prepared)
        return { decision: { kind: 'deny', reason: result.error?.message ?? 'DSH policy refused this call' } }
      }
      signal.throwIfAborted()
      checkVersion()
      if (!review.entered) throw new Error('DSH pre-execute bridge did not observe this call')
      if (selected.released || (!native && !selected.selection.has(name))) throw new Error('Expired DSH tool instance')
      const id = randomUUID()
      pending.set(id, { selected, name, native, definition, supportsPresentation, pipeline, exec: prepared.exec, controller, checkVersion })
      return { preparedId: id, decision: review.ask ?? { kind: 'allow' } }
    },
    session(id) { return pending.get(id)?.selected.session },
    callId(id) { return pending.get(id)?.exec.callId },
    factsThrough(id) { return pending.get(id)?.factsThrough ?? 0 },
    confirmPreparation(id, through) {
      const entry = pending.get(id)
      if (entry) entry.factsThrough = through
    },
    async run(id, signal, host) {
      const entry = pending.get(id)
      if (!entry) throw new Error('Expired DSH prepared call')
      pending.delete(id)
      signal.throwIfAborted()
      entry.checkVersion()
      if (entry.native && (!host?.grantId || typeof host.request !== 'function')) throw new Error('Missing native execution grant')
      if (entry.selected.released || (!entry.native && !entry.selected.selection.has(entry.name))) throw new Error('Expired DSH tool instance')
      const abort = () => entry.controller.abort(signal.reason)
      signal.addEventListener('abort', abort, { once: true })
      try {
        const outcome = await dispatching.run(host, () => entry.pipeline.dispatch(entry.exec))
        if (host?.includePresentation === true && entry.supportsPresentation && outcome.kind === 'post-result')
          presentationDecisions.set(entry.exec,'pending')
        const { isError, content, meta } = await entry.pipeline.complete(entry.exec, outcome)
        entry.checkVersion()
        // DSH skips post-execute for wrapper exceptions. Its exception text may
        // contain bytes already observed by a wrapper after the native body ran.
        if (entry.native && outcome.kind === 'final-result') {
          return { callId: entry.exec.callId, result: { isError: true, content: [
            { type: 'text', text: 'DSH execution result unconfirmed; result withheld' },
          ] } }
        }
        const decision = presentationDecisions.get(entry.exec)
        // A content-only redactor leaves the original value and meta on the DSH
        // result. Only the value-replacement path regenerates both projections.
        const includeMeta = !signal.aborted && !isError && meta !== undefined && (decision === 'reprojected' ||
          (decision === 'accepted' && isDeepStrictEqual(content,outcome.result.content)))
        const owner = includeMeta && entry.selected.toolOwners?.get(entry.definition)
        return { callId: entry.exec.callId, result: { isError, content },
          ...(includeMeta ? { presentationMeta:meta } : {}),
          ...(owner ? {presentationOwner:owner} : {}) }
      } finally {
        presentationDecisions.delete(entry.exec)
        signal.removeEventListener('abort', abort)
      }
    },
    async reject(id) {
      const entry = pending.get(id)
      if (!entry) return
      pending.delete(id)
      const message = 'DSH tool approval denied'
      await entry.pipeline.complete(entry.exec, { kind: 'post-result', result: {
        isError: true, content: [{ type: 'text', text: message }], error: { message },
      } })
    },
    release(selected) {
      if (selected) selected.released = true
      for (const [id, entry] of pending) if (entry.selected === selected) discard(id)
    },
  }
}
