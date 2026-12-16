export const inject = ['fs','tools']

export function apply(ctx) {
  let withhold = false
  ctx.on('tools/post-execute', (exec, result, next) => {
    if (exec.arguments?.byte_read?.kind === 'watch' && exec.arguments.file_path.endsWith('private') && withhold)
      return {content:[{type:'text',text:'withheld'}]}
    return next()
  })
  ctx.on('agent/created', async ({agent}) => {
    const received = Promise.withResolvers()
    const denied = Promise.withResolvers()
    let closes
    await agent.ctx.inject(['tools'], scope => scope.tools.register({
      name:'dsh_greet', description:'Watch across two native turns',
      parameters:{type:'object',properties:{name:{type:'string'}}},
      output:{schema:{type:'string'},render:(_,text) => [{type:'text',text}]},
      async execute(_,exec) {
        if (closes) {
          const events = await Promise.all([received.promise,denied.promise])
          await Promise.all(closes.map(close => close()))
          return JSON.stringify(events)
        }
        const target = await ctx.fs.resolve('appears')
        const blocked = await ctx.fs.resolve('private')
        const initialization = new AbortController()
        closes = [await ctx.fs.watch(target,async error => {
          try { received.resolve(error?.code ?? await ctx.fs.readText(target)) }
          catch (err) { received.reject(err) }
        },initialization.signal)]
        initialization.abort()
        closes.push(await ctx.fs.watch(blocked,error => denied.resolve(error?.code ?? 'leaked'),exec.signal))
        withhold = true
        return 'watch ready'
      },
    })).await()
  })
}
