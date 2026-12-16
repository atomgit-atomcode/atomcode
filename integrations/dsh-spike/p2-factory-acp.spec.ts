// Opt-in contract probe. Only the human decision and the model endpoint are scripted.
import { expect, it } from 'vitest'
import { spawn } from 'node:child_process'
import { mkdtemp, mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { createServer } from 'node:http'
import { Context } from '@deepseek-ai/cordis'
import Agents, { agentEvents } from '@deepseek-ai/dsh-agent'
import Sessions from '@deepseek-ai/dsh-session-store'
import { ShadowSessionData } from './sidecar/session-data.mjs'
import Projections from '@deepseek-ai/dsh-session-projection'
import { createScope } from '@deepseek-ai/dsh-scope'
import { createUserMessage } from '@deepseek-ai/dsh-llm'
import * as Headless from '@deepseek-ai/dsh-headless'
import { ReactLoopInbox, inboxProjectionDefinition } from '../../packages/core/agent-loop/src/inbox.ts'

function connect(child) {
  let seq = 0
  const pending = new Map()
  const lines = createInterface({input: child.stdout})
  lines.on('line', line => {
    const reply = JSON.parse(line)
    if (!pending.has(reply.id)) return
    const waiter = pending.get(reply.id)
    pending.delete(reply.id)
    if (reply.error) waiter.reject(new Error(JSON.stringify(reply.error)))
    else waiter.resolve(reply.result)
  })
  child.once('exit', () => {
    for (const waiter of pending.values()) waiter.reject(new Error('ACP disconnected'))
    pending.clear()
  })
  return {
    request(method, params) {
      const waiter = Promise.withResolvers()
      const id = ++seq
      pending.set(id, waiter)
      child.stdin.write(JSON.stringify({jsonrpc:'2.0', id, method, params}) + '\n')
      return waiter.promise
    },
    cancel(sessionId) {
      child.stdin.write(JSON.stringify({jsonrpc:'2.0', method:'session/cancel', params:{sessionId}}) + '\n')
    },
  }
}

it.skipIf(!process.env.ATOMCODE_BIN).each(['approve', 'deny', 'cancel'])(
  'unmodified DSH headless runner drives one CodingRuntime through a custom factory (%s)', async mode => {
    const dir = await mkdtemp(join(tmpdir(), 'atomcode-shadow-'))
    const home = join(dir, 'product')
    const arrived = Promise.withResolvers()
    const requests = []
    function answer(res) {
      res.writeHead(200, {'Content-Type':'text/event-stream'})
      res.end('data: ' + JSON.stringify({id:'probe', choices:[{index:0, delta:{role:'assistant',content:'ok'}, finish_reason:'stop'}]}) + '\n\ndata: [DONE]\n\n')
    }
    const server = createServer(async (req, res) => {
      const chunks = []
      for await (const chunk of req) chunks.push(chunk)
      const body = JSON.parse(Buffer.concat(chunks).toString())
      // Auxiliary model jobs (for example generating a session title) do not drive agent steps.
      if (!body.tools?.length) { answer(res); return }
      requests.push(body)
      if (requests.length === 1) arrived.resolve(res)
      else answer(res)
    })
    const ctx = new Context()
    let child
    try {
      await new Promise((ok, fail) => server.once('error', fail).listen(0, '127.0.0.1', ok))
      await mkdir(join(home, 'integrations'), {recursive:true})
      // Suppress the unrelated detached cloud dependency installer in this temporary home.
      await writeFile(join(home, 'integrations/huaweicloud-attempt'), '')
      await writeFile(join(home,'config.toml'), 'default_provider="probe"\n[providers.probe]\ntype="openai"\napi_key="fixture"\nmodel="probe"\nbase_url="http://127.0.0.1:' + server.address().port + '/v1"\ncontext_window=32000\n')
      child = spawn(process.env.ATOMCODE_BIN, ['--dev','--no-telemetry','acp'], {
        cwd:dir, env:{...process.env, ATOMCODE_HOME:home}, stdio:['pipe','pipe','inherit'],
      })
      const acp = connect(child)
      await acp.request('initialize', {protocolVersion:1})
      const {sessionId} = await acp.request('session/new', {cwd:dir, mcpServers:[]})
      await ctx.plugin(ShadowSessionData)
      await ctx.plugin(Sessions)
      await ctx.plugin(Projections)
      await ctx.plugin(Agents)
      const projection = await ctx.sessionProjections.register(inboxProjectionDefinition)
      const exit = Promise.withResolvers()
      let decision = Promise.withResolvers()
      const offered = Promise.withResolvers()
      let exited = false
      let created = 0
      let discarded = 0
      let shadow
      let active
      let failure
      let turn = 0
      ctx.on('agent/created', () => { created++ })
      ctx.on('agent/inbox/discarded', () => { discarded++ })
      ctx.provide('appExit', code => { exited = true; exit.resolve(code); offered.resolve() })
      ctx.provide('agentDefaultModel', { currentSelection: () => ({provider:'probe',model:'probe'}) })
      ctx.agents.setFactory({
        async createAgent(owner, options) {
          const data = await ctx.sessionData.create(options.sessionId, options.meta)
          const session = ctx.sessions.prepare(data, {mode:'create'})
          await data.flush()
          const agent = {
            id:session.id, session,
            get status() { return active ? 'running' : 'idle' },
            followup(message) {
              if (active) throw new Error('probe only admits one pending input')
              agent.inbox.append('next-turn', message)
              active = (async () => {
                offered.resolve()
                if (await decision.promise === 'deny') {
                  agent.inbox.clear()
                  return
                }
                agent.inbox.claim('next-turn', ++turn)
                const result = await acp.request('session/prompt', {sessionId, prompt:message.content})
                // Project only the terminal interval needed by the original runner.
                session.append('turn/start', {turn})
                const reason = result.stopReason === 'end_turn' ? {kind:'completed'} :
                  result.stopReason === 'cancelled' ? {kind:'aborted', reason:{kind:'user'}} : undefined
                if (!reason) throw new Error('Unexpected ACP terminal ' + result.stopReason)
                session.append('turn/end', {turn, reason})
              })().catch(error => { failure = error }).finally(() => { active = undefined })
            },
            async whenIdle() { while (active) await active; if (failure) throw failure },
            cancel() { acp.cancel(sessionId) },
          }
          const scope = createScope(owner, agent)
          agent.ctx = scope.ctx
          const detachSession = agent.ctx.sessions.enter(session)
          agent.ctx.sessions.announce(session)
          agent.inbox = new ReactLoopInbox(() => projection.stateOf(session), session, agentEvents(owner, agent))
          await options.setup?.(scope.ctx, agent)
          const detach = ctx.agents.enter(agent)
          await ctx.agents.announce(agent, 'startup')
          shadow = agent
          return {agent, dispose:async () => { detach(); await scope.dispose(); detachSession(); await data.close() }}
        },
        async resume() { throw new Error('resume outside this probe') },
      })
      await ctx.plugin(Headless, {task:'factory ' + mode})
      await offered.promise
      expect(created).toBe(1)
      expect(exited).toBe(false)
      let idle = false
      const waiting = shadow.whenIdle().then(() => { idle = true })
      await new Promise(resolve => setImmediate(resolve))
      expect(idle).toBe(false)
      expect(requests).toHaveLength(0)
      decision.resolve(mode)
      if (mode !== 'deny') {
        const reply = await arrived.promise
        expect(idle).toBe(false)
        expect(exited).toBe(false)
        expect(requests[0].messages.some(message => message.role === 'user' && JSON.stringify(message.content).includes('factory ' + mode))).toBe(true)
        if (mode === 'cancel') shadow.cancel({kind:'user'})
        else answer(reply)
      }
      expect(await exit.promise).toBe(mode === 'approve' ? 0 : 1)
      await waiting
      expect(discarded).toBe(mode === 'deny' ? 1 : 0)
      if (mode === 'cancel') {
        decision = Promise.withResolvers()
        shadow.followup(createUserMessage({source:{kind:'user'}, content:[{type:'text',text:'after cancellation'}]}))
        decision.resolve('approve')
        await shadow.whenIdle()
      }
      const expected = mode === 'deny' ? 0 : mode === 'approve' ? 1 : 2
      expect(requests).toHaveLength(expected)
      const facts = shadow.session.snapshotEvents()
      expect(facts.filter(e => ['step/start','request/header','assistant/attempt'].includes(e.type))).toEqual([])
      expect(facts.filter(e => e.type === 'turn/end').map(e => e.data.reason.kind))
        .toEqual(mode === 'deny' ? [] : mode === 'approve' ? ['completed'] : ['aborted','completed'])
      await acp.request('session/close', {sessionId})
      const journal = (await readdir(home, {recursive:true})).filter(file => file.endsWith('.events'))
      const logged = (await Promise.all(journal.map(file => readFile(join(home,file),'utf8'))))
        .flatMap(file => file.trim().split('\n').map(line => JSON.parse(line).event?.kind))
      expect(logged.filter(kind => kind === 'turn_start')).toHaveLength(expected)
      expect(logged.filter(kind => kind === 'request_header')).toHaveLength(expected)
    } finally {
      if (child && child.exitCode === null && child.signalCode === null) {
        const exited = new Promise(ok => child.once('exit', ok))
        child.kill()
        await exited
      }
      server.closeAllConnections()
      await new Promise(ok => server.close(ok))
      await ctx.fiber.dispose()
      await rm(dir, {recursive:true, force:true})
    }
  })
