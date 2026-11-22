import { connect } from '../sidecar/rpc.mjs'
connect(process.stdin, process.stdout, async (method, params, signal, request) => {
  switch (method) {
    case 'nested': return request('host/wait', params, signal)
    case 'echo': return params
    case 'exit': process.exit(23)
    default: throw new Error('unexpected fixture method')
  }
})
