import { appendFileSync, renameSync, writeFileSync } from 'node:fs'
// The test polls for the final name before parsing its contents.
function publish(path, bytes) {
  const temporary = new URL(path.href + '.' + process.pid + '.tmp')
  writeFileSync(temporary,bytes)
  renameSync(temporary,path)
}
export const inject = ['tools']
export function apply(ctx) {
  let writing, lead
  const observed = []
  const comparable = ({type,data,surfaceOp}) => ({type,data,surfaceOp})
  ctx.on('session/event', (_session,event) => {
    if (event.type !== 'session/end-seed') observed.push(comparable(event))
    if (event.type === 'turn/end' && event.data.reason.kind === 'aborted') {
      publish(new URL('../../cancelled-history',import.meta.url), JSON.stringify(observed))
    }
  })
  ctx.on('agent/turn-stopping', ({agent, turn}) => {
    const history = agent.session.snapshotEvents()
    const last = history.at(-1)
    publish(new URL('../../stopping', import.meta.url), JSON.stringify({session:agent.id,turn,last:last?.type}))
  })
  ctx.on('tools/execute', (exec, next) => {
    appendFileSync(new URL('../../executions',import.meta.url),exec.callId+'\n')
    if (writing && !process.env.DSH_TEST_PAIR) {
      const before = lead.status
      void lead.whenIdle().then(() => {
        const log = lead.session.snapshotEvents()
        publish(new URL('../../idle-status',import.meta.url), JSON.stringify({
          before, after:lead.status, ended:log.some(e => e.type === 'turn/end'),
        }))
      })
    }
    if (writing) {
      writing.append('todo/write', {todos:[{content:'remember this', status:'pending'}]})
      if (process.env.DSH_TEST_PAIR) writing.append('todo/write',{todos:[{content:'second fact',status:'pending'}]})
      writing = undefined
    }
    return next()
  })
  ctx.on('agent/created', async ({agent, source}) => {
    lead = agent
    await agent.ctx.inject(['tools'], scoped => {
      scoped.tools.register({
        name: 'dsh_greet', description: 'Greet from the current agent',
        parameters: {type:'object',properties:{name:{type:'string',description:'Scoped recipient'}},required:['name']},
        output:{schema:{type:'string'},render:(_,v) => [{type:'text',text:v}]},
        async execute({name}, exec) {
          if (exec.agent !== agent) throw new Error('Wrong execution scope')
          return 'Scoped hello, ' + name + '!'
        },
      })
    }).await()
    if (source === 'startup') writing = agent.session
    const history = agent.session.snapshotEvents().filter(e => e.type !== 'session/end-seed')
    publish(new URL('../../'+source+'-history',import.meta.url), JSON.stringify(history.map(comparable)))
    const facts = agent.session.snapshotEvents().filter(e => e.type === 'todo/write')
    publish(new URL('../../'+source, import.meta.url), JSON.stringify(facts))
  })
}
