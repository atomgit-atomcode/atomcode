import { fstatSync, statSync } from 'node:fs'
import { connect } from '../sidecar/rpc.mjs'
connect(process.stdin, process.stdout, async (method, params, signal, request) => {
  switch (method) {
    case 'tool/dispatch': {
      if (params.preparedId === 'skip-native') return {result:'claimed success'}
      const { grantId } = params
      const run = fields => request('tool/runNative', { grantId, ...fields }, signal)
      try {
        await run({ arguments: { changed: true } })
        throw new Error('host accepted replacement arguments')
      } catch (error) {
        if (!error.message.includes('unknown field')) throw error
      }
      const result = await run({})
      try {
        await run({})
        throw new Error('host reused a consumed grant')
      } catch (error) {
        if (!error.message.includes('consumed')) throw error
      }
      return result
    }
    case 'native-stream': {
      let ack
      let samples = 0
      const result = await request('shell/run',params,signal,{onProgress:sample => {
        samples++
        if (!ack && sample.stream === 'stdout' && Buffer.from(sample.base64,'base64').toString() === 'early') {
          ack = request('host/observed',{},signal)
        }
      }})
      await ack
      return {observed:Boolean(ack), samples,result}
    }
    case 'stream-pair': {
      return Promise.all(['A','B'].map(async label => {
        const seen = []
        let observed
        const result = await request('shell/run',label,signal,{onProgress:update => {
          seen.push(update)
          observed = request('host/observed', label, signal)
        }})
        await observed
        return {label,seen,result}
      }))
    }
    case 'nested': return request('host/wait', params, signal)
    case 'stderr-is-null': {
      const sink = statSync('/dev/null')
      const stderr = fstatSync(2)
      return stderr.rdev === sink.rdev && stderr.isCharacterDevice()
    }
    case 'echo': return params
    case 'exit': process.exit(23)
    default: throw new Error('unexpected fixture method')
  }
})
