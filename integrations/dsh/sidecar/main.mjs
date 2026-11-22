import { Console } from 'node:console'
import { connect } from './rpc.mjs'

const [major, minor] = process.versions.node.split('.').map(Number)
if (major < 24 || (major === 24 && minor < 9)) throw new Error('DSH requires Node >=24.9')

// Reserve stdout for framed messages before importing the DSH packages.
globalThis.console = new Console(process.stderr)
const { createToolHost } = await import('./tools.mjs')
connect(process.stdin, process.stdout, await createToolHost())
