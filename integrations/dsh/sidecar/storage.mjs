import Storage, {StorageError, storageBackendServiceKey, UNIT_NAME_RE} from '@deepseek-ai/dsh-storage'
import * as Domain from '@deepseek-ai/dsh-storage-domain'

export function createStorageBackend(request) {
  const units = new Map()
  let closed = false
  const closedError = () => new StorageError('closed', 'AtomCode storage is closed')

  async function open(input) {
    if (closed) throw closedError()
    const descriptor = structuredClone(input)
    if (![descriptor.name, ...descriptor.tables].every(name => typeof name === 'string' && UNIT_NAME_RE.test(name))) {
      throw new StorageError('malformed-medium', 'Invalid storage unit or table name')
    }
    if (units.has(descriptor.name)) throw new Error('Storage unit already open: ' + descriptor.name)
    let closing = false, unknown
    let tail = Promise.resolve()
    async function run(operation) {
      if (closing || closed) throw closedError()
      // Snapshot the arguments before enqueuing. A serialization failure has no effect on the medium.
      const args = JSON.parse(JSON.stringify(operation))
      const result = tail.then(async () => {
        if (unknown) throw unknown
        let reply
        try {
          reply = await request('storage/kv', {descriptor, ...args})
        } catch (error) {
          if (args.op === 'load') throw error
          unknown = new StorageError('unknown-state', String(error))
          throw unknown
        }
        if (reply?.error) {
          const error = new StorageError(reply.error.code, reply.error.message)
          if (error.code === 'unknown-state') unknown = error
          throw error
        }
        return reply?.value
      })
      tail = result.catch(() => {})
      return result
    }
    const unit = {
      loadAll: () => run({op:'load'}),
      putRecord: (table, key, value) => run({op:'put', table, key, value}),
      deleteRecord: (table, key) => run({op:'delete', table, keys:[key]}),
      deleteRecords: (table, keys) => run({op:'delete', table, keys}),
      setGlobal: value => run({op:'global', value}),
      async close() {
        closing = true
        await tail
        if (units.get(descriptor.name) === unit) units.delete(descriptor.name)
      },
    }
    units.set(descriptor.name, unit)
    try {
      await unit.loadAll()
      if (closed) throw closedError()
      return unit
    } catch (error) {
      await unit.close()
      throw error
    }
  }
  return {kv:{open}, async close() {
    closed = true
    await Promise.all(Array.from(units.values(), unit => unit.close()))
  }}
}

export async function installDomainStorage(parent, request) {
  const service = storageBackendServiceKey('atomcode')
  const ctx = parent.isolate('storage').isolate('storageDomain').isolate(service)
  await ctx.plugin(Storage).await()
  const backend = createStorageBackend(request)
  ctx.effect(() => {
    const unregister = ctx.storage.backend.register('atomcode', backend)
    return async () => { unregister(); await backend.close() }
  })
  ctx.provide(service, backend)
  await ctx.plugin(Domain, {backend:'atomcode', routes:{}}).await()
  return ctx
}
