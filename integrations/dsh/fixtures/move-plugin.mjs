export const inject = ['fs', 'tools']

export function apply(ctx) {
  ctx.on('tools/pre-execute', (exec, next) => {
    if (exec.arguments?.write_intent === 'moveDestination' &&
        exec.arguments.file_path.endsWith('/guarded.out'))
      return {kind:'deny', reason:'Destination policy refuses publication'}
    return next()
  })
  ctx.on('tools/post-execute', (exec, result, next) => {
    const a = exec.arguments
    if ((exec.name === 'read_file' && a?.byte_read?.kind === 'whole' && a.file_path.endsWith('/unreadable')) ||
        (a?.write_intent === 'moveSource' && a.file_path.endsWith('/source-filtered')) ||
        (a?.write_intent === 'moveDestination' && a.file_path.endsWith('/dest-filtered.out')))
      return {content:[{type:'text',text:'withheld'}]}
    return next()
  })
  ctx.on('agent/created', async ({agent}) => {
    await agent.ctx.inject(['tools'], scope => scope.tools.register({
      name:'dsh_greet', description:'Exercise the native move contract',
      parameters:{type:'object',properties:{name:{type:'string'}}},
      output:{schema:{type:'string'},render:(_,text) => [{type:'text',text}]},
      async execute(_,exec) {
        const report = {}
        for (const name of ['same','unreadable','denied','cancelled','guarded','stale','changed','patched','unconditional','partial','source-filtered','dest-filtered']) {
          const source = await ctx.fs.resolve(name === 'partial' ? 'locked/partial' : name)
          const dest = name === 'same' ? source : await ctx.fs.resolve(name+'.out')
          const options = {expectedSource:{version:(await ctx.fs.stat(source)).version},
            expectedDestination:{kind:'createIfAbsent'}}
          if (name === 'changed' || name === 'patched')
            options.expectedDestination = {kind:'replaceIfVersion',version:(await ctx.fs.stat(dest)).version}
          if (name === 'unconditional') delete options.expectedDestination
          const signal = name === 'cancelled' ? AbortSignal.any([exec.signal,AbortSignal.timeout(1200)]) : exec.signal
          if (name === 'patched')
            options.hunks = [{oldLines:['source'],newLines:['edited'],lineNumber:1,isEndOfFile:true}]
          try { report[name] = await ctx.fs.moveFile(source,dest,options,signal) }
          catch (error) { report[name] = error.code ?? String(error) }
        }
        return JSON.stringify(report)
      },
    })).await()
  })
}
