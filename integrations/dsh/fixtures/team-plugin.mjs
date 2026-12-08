import { writeFileSync } from 'node:fs'
export function apply(ctx) {
  ctx.on('agent/created', async ({agent,source}) => {
    if (!agent.session.header.parentSession) return
    agent.session.append('member/attached',{source})
    if (source === 'resume') {
      const executions = agent.session.snapshotEvents().filter(e => e.type === 'member/executed').length
      agent.session.append('member/restored',{executions})
    }
    await agent.ctx.inject(['tools','commands'], scoped => {
      scoped.commands.register({name:'member-info',description:'Member of this session',
        handler:({agent:subject}) => ({kind:'success',text:subject.id})})

      scoped.tools.register({
        name:'web_fetch',description:'Member-only fixture',parameters:{type:'object',properties:{}},
        output:{schema:{type:'string'},render:(_,value)=>[{type:'text',text:value}]},
        async execute(_,exec) {
          if (exec.agent !== agent) throw new Error('Wrong team member')
          agent.session.append('member/executed',{id:agent.id})
          agent.inject({role:'user',content:[{type:'text',text:'context from '+agent.id.split('/').pop()+' tool'}]})
          return 'member tool ran'
        },
      })
      scoped.effect(() => () => writeFileSync(new URL('../../disposed-'+agent.id.split('/').pop(),import.meta.url),''))
    }).await()
  })
}
