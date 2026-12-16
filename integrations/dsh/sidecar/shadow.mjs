import {nextStepInbox} from './inbox.mjs'
import { AsyncLocalStorage } from 'node:async_hooks'
import { randomUUID } from 'node:crypto'
import { isDeepStrictEqual } from 'node:util'
import {liveSessionHistory} from './session-history.mjs'
import { nativeHistory } from './history.mjs'
import {installWorkingDirectory} from './working-directory.mjs'
import {installFilesystem} from './fs.mjs'
import {installShell} from './shell.mjs'
import {installApproval} from './approval.mjs'
import {installQuestions} from './questions.mjs'
import Commands, {parseCommand} from '@deepseek-ai/dsh-commands'
import Agents, { agentEvents } from '@deepseek-ai/dsh-agent'
import Sessions from '@deepseek-ai/dsh-session-store'
import {ShadowSessionData} from './session-data.mjs'
import Projections from '@deepseek-ai/dsh-session-projection'
import { createScope } from '@deepseek-ai/dsh-scope'

function userText(message, method) {
  if (message?.role !== 'user' || !Array.isArray(message.content) ||
      !message.content.length || message.content.some(block => block.type !== 'text' || typeof block.text !== 'string')) {
    throw new Error(`DSH ${method} requires a text user message`)
  }
  return message.content.map(block => block.text).join('\n')
}

export async function shadowFactory(local, leadId, request, publishCommands = false, userQuestions = false, userApproval = false, defaultDirectory, filesystemReads = false, filesystemCreates = false, filesystemReplaces = false, filesystemWrites = false, filesystemDeletes = false, filesystemMoves = false, filesystemWatch = false, shellBatch = false) {
  const bindings = new Map()
  const instances = new WeakMap()
  let nextInstance = 0
  function commandInstance(definition) {
    if (!definition) return undefined
    if (!instances.has(definition)) instances.set(definition, ++nextInstance)
    return instances.get(definition)
  }
  const origin = new AsyncLocalStorage()
  const closing = new AsyncLocalStorage()
  await local.plugin(ShadowSessionData).await()
  await local.plugin(Sessions).await()
  await local.plugin(Projections).await()
  await local.plugin(Agents).await()
  await local.plugin(Commands).await()
  function ownerOf(agent) {
    const call = origin.getStore()
    if (call && !call.open) return undefined
    const session = agent?.id ?? call?.sessionId
    if (call && session !== call.sessionId) return undefined
    if (session !== leadId || (agent && local.agents.get(session) !== agent)) return undefined
    const binding = bindings.get(session)
    return binding?.epoch ? {session, epoch:binding.epoch, signal:call?.signal ? AbortSignal.any([call.signal, binding.lifetime.signal]) : binding.lifetime.signal} : undefined
  }
  if (defaultDirectory) installWorkingDirectory(local, defaultDirectory, bindings, request)
  function operationOwner() {
    const call = origin.getStore()
    const binding = call?.open && bindings.get(call.sessionId)
    if (!binding?.epoch || binding.lifetime.signal.aborted) return undefined
    return {session:call.sessionId, epoch:binding.epoch, operation:call, cwd:binding.cwd, watchListener:call.watchListener, lifetime:binding.lifetime.signal, parentCall:call.origin.callId,
      signal:call.signal ? AbortSignal.any([call.signal,binding.lifetime.signal]) : binding.lifetime.signal}
  }
  if (shellBatch) await installShell(local, operationOwner, request)
  if (filesystemReads) installFilesystem(local, operationOwner, request, filesystemCreates, filesystemReplaces, filesystemWrites, filesystemDeletes, filesystemMoves, filesystemWatch ? (owner, callback, signal) => host.run({listener:true}, callback, 0, owner.session, signal, true) : undefined)
  if (userQuestions) await installQuestions(local, ownerOf, request)
  if (userApproval) await installApproval(local, ownerOf, request)
  local.agents.setFactory({
    async createAgent(owner, {sessionId}) {
      const binding = bindings.get(sessionId)
      if (!binding) throw new Error('No host binding for DSH session')
      const {lifetime} = binding
      let shadowSeq = 0
      let historyError
      let synchronize
      const { seed, resume, shadowEpoch, nativeThrough, parentSession, originalDirectory, workingDirectory, status = [0,false] } = await request('fact/open', {session: sessionId, nativeHistory:true}, lifetime.signal)
      lifetime.signal.throwIfAborted()
      binding.epoch = shadowEpoch
      const project = nativeHistory(sessionId)
      const inboxSeed = []
      const isClaim = record => record.native?.kind === 'injected' && record.native.origin?.extension?.namespace === 'dsh'
      const history = (nativeThrough === undefined ? seed : seed.flatMap(record => {
        const events = project(record)
        if (record.extension?.type === 'atomcode/plugin-inbox-edited' || isClaim(record)) inboxSeed.push(...events)
        return events
      })).map((event, seq) => ({...event, seq}))
      const data = await local.sessionData.create(sessionId,
        {...(parentSession ? {parentSession} : {}), ...(originalDirectory ? {cwd:originalDirectory} : {})},
        resume || history.length ? {seed:history} : {})
      let session
      try {
        session = local.sessions.prepare(data, {mode:'create'})
        await data.flush()
        lifetime.signal.throwIfAborted()
      } catch (error) {
        await data.close()
        throw error
      }
      binding.session = session
      binding.cwd = workingDirectory
      let mirroring = false
      let nativeClaim = false
      let cursor = nativeThrough
      let nativeStatus = status
      async function pull(wait) {
        const batch = await request('session/read',{session:sessionId, shadowEpoch, after:cursor, wait, statusRevision:nativeStatus[0]}, lifetime.signal)
        if (batch.status && batch.status[0] >= nativeStatus[0]) nativeStatus = batch.status
        mirroring = true
        try {
          for (const record of batch.records) {
            if (record.seq <= cursor) continue
            nativeClaim = isClaim(record)
            for (const e of project(record)) {
              if (e.surfaceOp) session.append(e.type,e.data,{surfaceOp:e.surfaceOp})
              else session.append(e.type,e.data)
            }
            cursor = record.seq
          }
          cursor = Math.max(cursor,batch.through)
        } finally { mirroring = false; nativeClaim = false }
        return batch.more
      }
      if (nativeThrough !== undefined) {
        synchronize = async () => {
          if (historyError) throw historyError
          while (await pull(false)) {}
        }
      }
      binding.synchronize = synchronize
      const stopObserving = local.on('session/event', (subject, event) => {
        // Session.append synchronously publishes its event and disallows
        // reentrant appends. Later writes from plugin observers remain local facts.
        if (subject.id !== sessionId) return
        if (event.type !== 'user/message' || nativeClaim) binding.inbox?.observe(event)
        if (mirroring) return
        const scope = origin.getStore()
        const call = scope?.open ? scope : undefined
        const params = {session: sessionId, shadowEpoch, shadowSeq: ++shadowSeq, factId: randomUUID(),
          origin: call?.origin ?? {listener: true}, event}
        const commit = request('fact/commit', params, lifetime.signal).then(ack => {
          if (ack !== params.shadowSeq) throw new Error('Unconfirmed DSH extension fact')
        })
        binding.tail = Promise.all([binding.tail, commit]).then(() => undefined)
        if (call) {
          if (call.sessionId === sessionId) call.through = params.shadowSeq
          call.confirmed.push(commit)
        }
        binding.tail.catch(error => console.error(error))
      })
      async function releaseAttachForTurn() {
        if (!binding.notifyDriveWait) return
        binding.notifyDriveWait = false
        await binding.tail
        await request('agent/waitingForTurn',{session:sessionId,shadowEpoch},lifetime.signal)
      }
      const active = new Set()
      let failure
      let injections
      let creationInjections = []
      let cancelGeneration = 0
      function submit(method, message) {
        const text = userText(message, method)
        if (!active.size) failure = undefined
        const generation = cancelGeneration
        const scope = closing.getStore()
        const boundary = method === 'steer' && scope?.open && scope.session === sessionId ? scope : undefined
        const send = () => {
          if (generation !== cancelGeneration) return {outcome:'cancelled'}
          if (boundary) boundary.sent++
          return request('agent/'+method, {session:sessionId, shadowEpoch, text,
            ...(boundary ? {boundary:boundary.id} : {})}, lifetime.signal)
        }
        // Include a synchronous steer queued behind an injection in this reply.
        if (boundary && injections) boundary.launches.push(injections)
        const pending = Promise.resolve(injections ? injections.then(send) : send()).then(({outcome}) => {
          if (outcome === 'denied') agentEvents(owner, agent).emit('agent/inbox/discarded', {message})
          else if (outcome !== 'completed' && outcome !== 'cancelled') throw new Error('Unknown DSH turn outcome')
        }).catch(error => { failure = error }).finally(() => active.delete(pending))
        active.add(pending)
      }
      const agent = {
        id: sessionId,
        session,
        get status() { return active.size || nativeStatus[1] ? 'running' : 'idle' },
        inject(message) {
          const text = userText(message, 'inject')
          if (!active.size) failure = undefined
          const send = () => request('agent/inject', {session:sessionId,shadowEpoch,text}, lifetime.signal)
          const delivery = injections ? injections.then(send) : send()
          injections = delivery
          creationInjections?.push(delivery)
          const call = origin.getStore()
          if (call?.open) call.confirmed.push(delivery)
          void delivery.catch(error => { failure = error }).finally(() => {
            if (injections === delivery) injections = undefined
          })
        },
        followup(message) { submit('followup', message) },
        steer(message) { submit('steer', message) },
        cancel() {
          cancelGeneration++
          if (active.size) {
            const stopping = request('agent/cancel', {session:sessionId, shadowEpoch}, lifetime.signal).catch(error => {
              failure = error
            }).finally(() => active.delete(stopping))
            active.add(stopping)
          }
        },
        async whenIdle() {
          do {
            if (injections) await injections
            if (active.size) await releaseAttachForTurn()
            while (active.size) await Promise.all(active)
            if (failure) throw failure
            if (synchronize) {
              await synchronize()
              while (nativeStatus[1]) {
                await releaseAttachForTurn()
                await pull(true)
                await synchronize()
              }
            }
          } while (active.size || injections)
        },
      }
      binding.inbox = nextStepInbox(session,nativeThrough === undefined ? history : inboxSeed,(type,event) => agentEvents(owner,agent).emit(type,event))
      agent.inbox = binding.inbox.inbox
      let revision = 0
      let lastCommands = '[]'
      async function publish() {
        const commands = local.commands.list(agent).map(d => ({
          ...d, instance:commandInstance(local.commands.find(agent, d.name)),
        }))
        const snapshot = JSON.stringify(commands)
        if (snapshot === lastCommands) return
        lastCommands = snapshot
        const current = ++revision
        try {
          await request('commands/publish',{session:sessionId,shadowEpoch,revision:current,commands},lifetime.signal)
        } catch (error) {
          if (revision === current) lastCommands = undefined
          throw error
        }
      }
      const scope = createScope(local, agent)
      agent.ctx = scope.ctx
      let detachAgent, detachSession, stopCommands
      let disposal
      const dispose = () => disposal ??= (async () => {
        lifetime.abort()
        stopObserving()
        stopCommands?.()
        detachAgent?.()
        try { await scope.dispose() } finally {
          detachSession?.()
          await data.close()
        }
      })()
      binding.dispose = dispose
      try {
        detachSession = local.sessions.enter(session)
        local.sessions.announce(session)
        detachAgent = local.agents.enter(agent)
        binding.entered.resolve()
        if (publishCommands) {
          stopCommands = local.on('commands/change', () => publish().catch(error => {
            if (!lifetime.signal.aborted) console.error(error)
          }))
          await publish()
        }
        if (synchronize) {
          void (async () => { while (!lifetime.signal.aborted) await pull(true) })().catch(error => {
            if (lifetime.signal.aborted) return
            historyError = error
            console.error(error)
          })
        }
        await local.agents.announce(agent, resume ? 'resume' : 'startup')
        await Promise.all(creationInjections)
        creationInjections = undefined
        lifetime.signal.throwIfAborted()
        return {agent, dispose}
      } catch (error) {
        await dispose()
        throw error
      }
    },
    async resume() { throw new Error('DSH session replay is unavailable') },
  })
  async function boundAgent(session, hook, signal) {
    const binding = bindings.get(session)
    // A creation observer may itself await this turn. Wait only for registry entry.
    if (binding) await binding.entered.promise
    signal.throwIfAborted()
    const agent = local.agents.get(session)
    if (!agent || !binding || binding !== bindings.get(session)) throw new Error(`Unknown ${hook} agent`)
    return agent
  }
  let historyReader
  const host = {
    async readHistory({session,query}, signal, send) {
      if (session !== leadId) throw Error('Browser history requires the current lead session')
      await boundAgent(session, 'history', signal)
      const binding = bindings.get(session)
      if (!binding?.session) throw Error('Shadow history unavailable')
      const lifetime = AbortSignal.any([signal,binding.lifetime.signal])
      historyReader ??= liveSessionHistory(local)
      if (!send) return historyReader.page(binding,query,lifetime)
      for await (const frame of historyReader.follow(binding,query,lifetime)) await send(frame,lifetime)
      return null
    },
    agents() { return [...bindings.keys()].map(id => local.agents.get(id)).filter(Boolean) },
    agentFor(sessionId) { return local.agents.get(sessionId) },
    async listCommands({session}, signal) {
      const agent = await boundAgent(session, 'command', signal)
      return local.commands.list(agent)
    },
    async executeCommand({session, line, instance, attachments = []}, signal) {
      const agent = await boundAgent(session, 'command', signal)
      const binding = bindings.get(session)
      if (!binding || local.agents.get(session) !== agent) throw new Error('Command agent was replaced')
      const executionSignal = AbortSignal.any([signal,binding.lifetime.signal])
      const commandId = randomUUID()
      return this.run({commandId}, async () => {
        signal.throwIfAborted()
        if (local.agents.get(session) !== agent) throw new Error('Command agent was replaced')
        if (instance !== undefined && commandInstance(local.commands.find(agent, parseCommand(line)?.name)) !== instance) {
          throw new Error('DSH command was replaced')
        }
        try {
          const execution = await local.commands.execute(agent, line, attachments, executionSignal)
          return {execution:execution ?? null}
        } catch (error) {
          // DSH writes command/done even for a throwing handler. Confirm its
          // journal writes before returning the error to the calling driver.
          return {error:String(error?.message ?? error)}
        }
      }, 0, session, signal)
    },
    async preStep(params, signal) {
      const {session, messages, turn, step, modelSelection} = params
      const agent = await boundAgent(session, 'pre-step', signal)
      const claimed = structuredClone(messages)
      return this.run({listener:true}, async () => {
        signal.throwIfAborted()
        const inbox = bindings.get(session).inbox
        const proposed = claimed.concat(inbox.offer(claimed.length > 0 || step > 1))
        let appended = []
        try {
          const result = await agentEvents(local, agent).waterfall('agent/pre-step',
            {messages:proposed, turn, step, modelSelection, signal},
            async () => ({kind:'enter', messages:proposed}))
          signal.throwIfAborted()
          if (result.kind === 'reject') return {kind:'reject'}
          if (result.kind !== 'enter' || !Array.isArray(result.messages) ||
              !isDeepStrictEqual(result.messages.slice(0, messages.length), messages)) {
            throw new Error('DSH pre-step changed claimed input')
          }
          const additions = result.messages.slice(messages.length)
          for (const message of additions) userText(message, 'pre-step')
          appended = additions
          return {kind:'enter', appended, ...(result.startsRequestSeries === true ? {startsRequestSeries:true} : {})}
        } finally { inbox.finish(appended) }
      }, 0, session, signal)
    },
    async turnStopping({session, turn, boundary}, signal) {
      const agent = await boundAgent(session, 'turn-stopping', signal)
      return this.run({listener:true}, async () => {
        signal.throwIfAborted()
        try {
          const scope = {id:boundary,session,open:Boolean(boundary),sent:0,launches:[]}
          try {
            await closing.run(scope, () => agentEvents(local, agent).serial('agent/turn-stopping', {turn, signal}))
          } finally { scope.open = false }
          await Promise.all(scope.launches)
          signal.throwIfAborted()
          return boundary ? {steers:scope.sent} : {}
        } catch (error) {
          signal.throwIfAborted()
          return {listenerError:String(error?.message ?? error)}
        }
      }, 0, session, signal)
    },
    async attach(sessionId = leadId, notifyDriveWait = false) {
      if (bindings.has(sessionId)) throw new Error('Shadow session already bound')
      const binding = {notifyDriveWait, entered:Promise.withResolvers(), lifetime:new AbortController(), tail:Promise.resolve()}
      bindings.set(sessionId,binding)
      try {
        binding.handle = await local.agents.create({sessionId})
        binding.notifyDriveWait = false
        await binding.tail
      } catch (error) {
        binding.entered.resolve()
        if (bindings.get(sessionId) === binding) bindings.delete(sessionId)
        binding.lifetime.abort()
        await binding.handle?.dispose()
        throw error
      }
    },
    async detach(sessionId) {
      const binding = bindings.get(sessionId)
      if (!binding) return
      binding.lifetime.abort()
      await binding.dispose?.()
      if (bindings.get(sessionId) === binding) bindings.delete(sessionId)
    },
    async run(call, execute, previous = 0, sessionId = leadId, signal, watchListener = false) {
      const binding = bindings.get(sessionId)
      if (binding?.synchronize) await binding.synchronize()
      const scope = {origin: call, watchListener, sessionId, signal, open: true, through: previous, confirmed: []}
      try {
        const result = await origin.run(scope, execute)
        scope.open = false
        await Promise.all(scope.confirmed)
        return {...result, factsThrough: scope.through}
      } finally {
        scope.open = false
      }
    },
  }
  return host
}
