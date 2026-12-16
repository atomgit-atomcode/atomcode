// CodingRuntime owns cd and rebuilds its tree when the directory changes.
import { WorkingDirectoryError } from '@deepseek-ai/dsh-working-directory'

export function installWorkingDirectory(ctx, defaultDirectory, bindings, requestHost) {
  const unavailable = message => new WorkingDirectoryError(message, 'WORKING_DIRECTORY_UNAVAILABLE')
  function bindingFor(session) {
    const binding = bindings.get(session?.id)
    if (!binding?.cwd || binding.session !== session || binding.lifetime.signal.aborted) {
      throw unavailable('No live AtomCode working directory for this session')
    }
    return binding
  }
  ctx.provide('workingDirectory', {
    defaultDirectory,
    get(session) { return bindingFor(session).cwd },
    // AtomCode runs tools only on the local machine.
    host() { return undefined },
    async ensure(agent, signal) {
      const binding = bindingFor(agent.session)
      if (agent !== ctx.agents.get(agent.session.id)) throw unavailable('Obsolete AtomCode agent')
      const control = signal ? AbortSignal.any([binding.lifetime.signal, signal]) : binding.lifetime.signal
      control.throwIfAborted()
      return ctx.waterfall('working-directory/access', {agent, path:null, signal:control}, async () => {
        try {
          const cwd = await requestHost('workingDirectory/ensure', {session:agent.session.id,shadowEpoch:binding.epoch}, control)
          control.throwIfAborted()
          if (cwd !== bindingFor(agent.session).cwd) throw unavailable('AtomCode working directory changed')
          return cwd
        } catch (error) {
          control.throwIfAborted()
          throw unavailable(String(error.message ?? error))
        }
      })
    },
    async set() { throw unavailable('Change the working directory through AtomCode /cd') },
  })
}
