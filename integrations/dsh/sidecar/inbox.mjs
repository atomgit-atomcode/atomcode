// Pending plugin context is projected from the native journal. Only CodingRuntime
// can claim it: its committed injection reappears as a mirrored user/message.
import {isDeepStrictEqual} from 'node:util'

const editEvent = 'atomcode/plugin-inbox-edited'

export function nextStepInbox(session, seed, notify) {
  let pending = []
  let offered = new Set()
  function observe(event) {
    if (event.type === editEvent) {
      const {removed, before, inserted} = event.data
      const rest = pending.filter(item => !removed.includes(item.id))
      const at = before === null ? rest.length : rest.findIndex(item => item.id === before)
      // A native claim may have consumed the anchor before the edit was journaled.
      rest.splice(at < 0 ? rest.length : at,0,...inserted)
      pending = rest
    }
    if (event.type === 'user/message') {
      const index = pending.findIndex(item => item.id === event.data.id &&
        isDeepStrictEqual(item.source,event.data.source) && isDeepStrictEqual(item.content,event.data.content))
      if (index >= 0) {
        pending.splice(index,1)
        offered.delete(event.data.id)
      }
    }
  }
  for (const event of seed) observe(event)
  const visible = () => pending.filter(item => !offered.has(item.id))
  const unsupported = () => { throw new Error('Use agent.followup() to request a new AtomCode turn') }
  function splice(target,start,count,inserted) {
    if (target !== 'next-step') return unsupported()
    const items = visible()
    const after = items.slice()
    const removed = after.splice(start,count,...inserted)
    if (!removed.length && !inserted.length) return []
    for (const item of inserted) {
      if (!item || typeof item.id !== 'string' || !item.id || offered.has(item.id) ||
          item.role !== 'user' || typeof item.source?.kind !== 'string' ||
          item.content?.length !== 1 || item.content[0].type !== 'text' || typeof item.content[0].text !== 'string') {
        throw new Error('Expected a uniquely identified next-step text message')
      }
    }
    if (new Set(after.map(item => item.id)).size !== after.length) throw new Error('Duplicate pending message')
    const before = inserted.length ? after[after.indexOf(inserted[0])+inserted.length]?.id ?? null : null
    const event = session.append(editEvent,{before,removed:removed.map(m => m.id),inserted})
    for (const message of removed) notify('agent/inbox/discarded',{message})
    for (const message of event.data.inserted) notify('agent/inbox/inserted',{message})
    return removed
  }
  const inbox = {
    get nextStep() { return Object.freeze(structuredClone(visible())) },
    clear: unsupported,
    splice,
    append(target,message) { splice(target,Infinity,0,[message]) },
    prepend(target,message) { splice(target,0,0,[message]) },
    replace(id,message) {
      const index = visible().findIndex(item => item.id === id)
      if (index < 0) return false
      splice('next-step',index,1,[message])
      return true
    },
    remove(id) {
      const index = visible().findIndex(item => item.id === id)
      if (index < 0) return false
      splice('next-step',index,1,[])
      return true
    },
  }
  return {inbox,observe,
    offer(entering) {
      // A failed/rejected step leaves no native injection. Reoffer those
      // messages at the next actual boundary, including after reconstruction.
      const messages = entering ? structuredClone(pending) : []
      offered = new Set(messages.map(message => message.id))
      return messages
    },
    finish(entered) {
      // Keep returned IDs hidden until the native history subscription observes
      // their commit. A subsequent boundary retries anything still unconfirmed.
      const accepted = new Set(entered.map(message => message.id))
      offered = new Set([...offered].filter(id => accepted.has(id)))
    },
  }
}
