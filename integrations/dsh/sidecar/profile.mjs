// Compose before Loader imports any user code. Only the host owns these rows,
// including when their services are introduced by a later bridge phase.
import { applyEntryPatches } from '@deepseek-ai/cordis-plugin-include'
import { isDeepStrictEqual } from 'node:util'

const protectedIds = new Set([
  'workingDirectory', 'fs', 'shell', 'userQuestions', 'approval', 'storage', 'storage-domain',
  'agentDefaultModel', 'agent-factory', 'session', 'session-projection', 'tools', 'tool-registry-native', 'session-data',
])

function visit(entries, callback, ancestors = []) {
  for (const entry of entries) {
    callback(entry, ancestors)
    if (entry.group && Array.isArray(entry.config)) {
      visit(entry.config, callback, [...ancestors, entry.id])
    }
  }
}

function protectedRows(entries) {
  const rows = new Map()
  visit(entries, (entry, ancestors) => {
    if (protectedIds.has(entry.id)) rows.set(entry.id, { entry, ancestors })
  })
  return rows
}

// A rejected bundle leaves the previous composition intact. Callers pass the
// profile's own patch as a final layer so it is checked under the same rules.
export function composeProfile(hostRows, layers) {
  let entries = structuredClone(hostRows)
  const protectedBefore = protectedRows(entries)
  const rejected = []
  const owners = new Map()
  for (const { packageName, patches, approvedModules } of layers) {
    try {
      for (const patch of patches) {
        if (protectedIds.has(patch.id)) throw new Error('protected row: ' + patch.id)
        visit(patch.insert ?? [], entry => {
          if (protectedIds.has(entry.id)) throw new Error('protected row: ' + entry.id)
        })
      }
      const patched = applyEntryPatches(entries, patches, (message, ...args) => {
        throw new Error(message + ' ' + JSON.stringify(args))
      })
      // Cordis Include 1.2 returns { data, index }; earlier releases return the entries.
      const candidate = Array.isArray(patched) ? patched : patched.data
      const ids = new Set()
      visit(candidate, entry => {
        if (entry.id && ids.has(entry.id)) throw new Error('duplicate row: ' + entry.id)
        if (entry.id) ids.add(entry.id)
      })
      // Replacing or disabling a parent group can affect a protected descendant.
      // Refuse patches to its ancestors even if the final child data looks equal.
      const ancestors = new Set([...protectedBefore.values()].flatMap(row => row.ancestors))
      if (patches.some(p => ancestors.has(p.id) && !p.insert)) {
        throw new Error('patch changes parent of protected row')
      }
      if (!isDeepStrictEqual(protectedRows(candidate), protectedBefore)) {
        throw new Error('patch changes protected host rows')
      }
      const nextOwners = new Map(owners)
      if (approvedModules) {
        // Every newly introduced implementation must belong to a package whose
        // installed code and this profile patch were approved together.
        const eligible = approvedModules.filter(pkg => !rejected.some(layer => layer.packageName === pkg))
        const previous = new Map()
        visit(entries, entry => previous.set(entry.id, entry))
        visit(candidate, entry => {
          const old = previous.get(entry.id)
          if (old && old.name === entry.name && old.group === entry.group) return
          const name = entry.name ?? ''
          const owner = eligible.find(pkg => name === pkg ||
            (name.startsWith(pkg + '/') && name.slice(pkg.length + 1).split('/').every(part => /^[a-zA-Z0-9_-][a-zA-Z0-9._-]*$/.test(part))))
          if (!owner || !entry.id) throw new Error('profile row requires an approved package: ' + name)
          nextOwners.set(entry.id, owner)
        })
      } else {
        for (const patch of patches) {
          visit(patch.insert ?? [], entry => { if (entry.id) nextOwners.set(entry.id, packageName) })
        }
      }
      for (const [id, pkg] of nextOwners) owners.set(id, pkg)
      entries = candidate
    } catch (error) {
      rejected.push({ packageName, reason: String(error.message ?? error) })
    }
  }
  return { entries, rejected, owners }
}
