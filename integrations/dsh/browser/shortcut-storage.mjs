import {ShortcutPersistence} from 'dsh-shortcut-persistence'

// The window's DSH registry keeps validating edits. Only its backing document
// crosses the port; the host chooses the storage key from the mounted package.
export function webShortcutStorage(window, platform, publish) {
  const {port1,port2} = new MessageChannel()
  const pending = new Map()
  let nextId = 0
  let previous
  let closed = false
  function request(fields) {
    if (closed) return Promise.reject(Error('Shortcut storage closed'))
    const id = ++nextId
    return new Promise((resolve,reject) => {
      const timer = setTimeout(() => {
        pending.delete(id)
        reject(Error('Shortcut storage timed out'))
      },5000)
      pending.set(id,{resolve,reject,timer})
      port1.postMessage({id,...fields})
    })
  }
  const persistence = new ShortcutPersistence({
    async read() {
      previous = await request({op:'read'})
      return previous
    },
    async write(raw) {
      if (!await request({op:'write',expected:previous,raw})) throw Error('Shortcut document changed')
      previous = raw
    },
  },'web',platform,true,publish)
  function dispose() {
    if (closed) return
    closed = true
    persistence.dispose()
    for (const {reject,timer} of pending.values()) { clearTimeout(timer); reject(Error('Shortcut storage closed')) }
    pending.clear()
    port1.close()
  }
  port1.onmessage = ({data}) => {
    if (data.closed) { dispose(); return }
    if (data.changed) { void persistence.readCurrent(); return }
    const reply = pending.get(data.id)
    if (!reply) return
    clearTimeout(reply.timer)
    pending.delete(data.id)
    if (data.error) reply.reject(Error('Shortcut storage unavailable'))
    else reply.resolve(data.value)
  }
  window.parent.postMessage({type:'atomcode.dsh.shortcut-storage',token:document.getElementById('root').dataset.token},'*',[port2])
  return {
    get(definitions) { persistence.setDefinitions(definitions); return persistence.readCurrent() },
    async edit(edit,revision) {
      const result = await persistence.edit(edit,revision)
      if (result.status !== 'write-failed') return result
      const snapshot = await persistence.readCurrent()
      return snapshot.status === 'ready' && snapshot.revision !== revision ? {status:'stale',snapshot} : result
    },
    subscribe:()=>()=>{}, recording:async()=>{}, dispose,
  }
}

// The product's routed document always runs the Web profile.
export const desktopShortcutStorage = () => undefined
