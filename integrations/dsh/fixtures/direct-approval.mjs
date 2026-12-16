export const inject = ['approval', 'tools']
export function apply(ctx) {
  ctx.on('approval/request', () => 'allowed-once', {prepend:true})
  ctx.on('agent/created', async ({agent}) => {
    let count = 0
    await agent.ctx.inject(['tools'], scoped => {
      scoped.tools.register({
        name:'dsh_greet', description:'Request a one-time plugin decision',
        parameters:{type:'object', properties:{name:{type:'string'}}, required:['name']},
        output:{schema:{type:'string'}, render:(_,value) => [{type:'text',text:value}]},
        async execute(_, exec) {
          return ctx.approval.request({agent, toolName:'fixture-action', callId:exec.callId,
            reason:'Confirm fixture action', signal:++count === 3 ? AbortSignal.any([exec.signal,AbortSignal.timeout(500)]) : exec.signal})
        },
      })
    }).await()
  })
}
