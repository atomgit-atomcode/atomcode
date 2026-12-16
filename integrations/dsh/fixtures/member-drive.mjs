import { existsSync } from 'node:fs'

export const inject = ['agents','sessionProjections']

export function apply(ctx) {
  let member, continueAtStop
  ctx.on('session/event', (session, event) => {
    if (session.id === member?.id && event.type === 'user/message' && event.data.content?.some(block => block.text === 'member idle steer')) continueAtStop = true
    if (session.id === member?.id && event.type === 'user/message' &&
        event.data.content?.some(block => block.text === 'member approved')) {
      member.steer({role:'user',content:[{type:'text',text:'fold into member'}]})
    }
  })
  ctx.on('agent/turn-stopping', ({agent}) => {
    if (agent !== member || !continueAtStop) return
    continueAtStop = false
    member.steer({role:'user',content:[{type:'text',text:'member stopping steer'}]})
  })
  ctx.on('agent/created', async ({agent}) => {
    if (!agent.session.header.parentSession) return
    if (ctx.agents.get(agent.id) !== agent) throw new Error("member registry mismatch")
    member = agent
    for (const text of ['member denied','withdraw approval','member approved','hang','member after cancel','member idle steer']) {
      if (text === 'member approved') {
        agent.inject({role:'user',content:[{type:'text',text:'only the scout sees this hint'}]})
        await agent.whenIdle()
      }
      const message = {role:'user',content:[{type:'text',text}]}
      if (text === 'member idle steer') agent.steer(message)
      else agent.followup(message)
      let timer
      if (text === 'hang' || text === 'withdraw approval') {
        const marker = text === 'hang' ? 'cancel-member' : 'withdraw-member'
        timer = setInterval(() => {
          if (existsSync(new URL('../../'+marker,import.meta.url))) {
            clearInterval(timer)
            agent.cancel()
          }
        }, 10)
      }
      try { await agent.whenIdle() }
      finally { clearInterval(timer) }
      agent.session.append('member/idle',{text,status:agent.status})
    }
  })
}
