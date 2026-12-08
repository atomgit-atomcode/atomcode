export function apply(ctx) {
  let lead
  const send = text => lead.steer({role:'user', content:[{type:'text',text}]})
  ctx.on('session/event', (session, event) => {
    if (session.id === lead?.id && event.type === 'user/message' &&
        event.data.content?.some(block => block.text === 'start by steering')) {
      send('change direction')
    }
  })
  ctx.on('agent/created', async ({agent}) => {
    lead = agent
    send('denied steering')
    await agent.whenIdle()
    send('start by steering')
    await agent.whenIdle()
    agent.session.append('steer/idle', {status:agent.status})
  })
}
