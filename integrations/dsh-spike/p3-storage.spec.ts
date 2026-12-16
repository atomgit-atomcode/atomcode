import { connect } from 'node:net'
import { afterAll, describe, expect, it, vi } from 'vitest'
import { createInterface } from 'node:readline'
import { runKvBackendContract } from '../../packages/storage/storage/tests/contract.ts'
import { createStorageBackend } from './sidecar/storage.mjs'

// The ignored Rust integration test starts this suite with a disposable Unix socket.
describe.skipIf(!process.env.DSH_STORAGE_SOCKET)('native storage RPC', () => {
  let medium = 0
  const sockets = new Set<ReturnType<typeof connect>>()
  afterAll(() => { for (const socket of sockets) socket.destroy() })
  runKvBackendContract('AtomCode', async () => {
    const id = ++medium
    const socket = connect(process.env.DSH_STORAGE_SOCKET!)
    sockets.add(socket)
    const lines = createInterface({input:socket})[Symbol.asyncIterator]()
    const request = async (_method: string, params: object) => {
      socket.write(JSON.stringify({id,params}) + '\n')
      const reply = await lines.next()
      if (reply.done) throw new Error('storage fixture closed')
      return JSON.parse(reply.value)
    }
    const create = () => createStorageBackend(request)
    return {backend:create(), reopen:async () => create()}
  })
})


it('withholds later operations after an unconfirmed write until the handle is reopened', async () => {
  const request = vi.fn(async (_method, params) => {
    if (params.op === 'put') throw new Error('lost acknowledgement')
    return {value:{tables:{visits:{}},global:null}}
  })
  const backend = createStorageBackend(request)
  const spec = {name:'visits',version:1,tables:['visits'],hasGlobal:false}
  const unit = await backend.kv.open(spec)
  await expect(unit.putRecord('visits','first','TUI')).rejects.toMatchObject({code:'unknown-state'})
  await expect(unit.loadAll()).rejects.toMatchObject({code:'unknown-state'})
  expect(request).toHaveBeenCalledTimes(2)
  await unit.close()
  await expect(unit.loadAll()).rejects.toMatchObject({code:'closed'})
  await backend.kv.open(spec)
  expect(request).toHaveBeenCalledTimes(3)
  await backend.close()
})
