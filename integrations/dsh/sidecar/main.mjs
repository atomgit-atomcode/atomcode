import {installHostPeers} from './host-peers.mjs'
export {hostPeers} from './host-peers.mjs'
import { Console } from 'node:console'
import { connect } from './rpc.mjs'

// Reserve stdout for protocol messages. Report startup errors through the
// handshake so that a frontend need not inherit the child's stderr.
globalThis.console = new Console(process.stderr)
let host
connect(process.stdin, process.stdout, async (method, params, signal, request) => {
  if (method === 'initialize' && !host) {
    const [major, minor] = process.versions.node.split('.').map(Number)
    if (major < 24 || (major === 24 && minor < 9)) {
      throw new Error('DSH requires Node >=24.9; found ' + process.versions.node)
    }
    if (params.bridgeProtocol !== 1) throw new Error('Unsupported DSH bridge protocol')
    if (params.profileDir && params.trustedBundles?.length) installHostPeers(params.profileDir,import.meta.url)
    host = import('./tools.mjs').then(({ createToolHost }) => createToolHost(undefined, params, policy => request('policy/require', policy), request))
  }
  if (!host) throw new Error('DSH has not been initialized')
  return (await host)(method, params, signal, request)
})
