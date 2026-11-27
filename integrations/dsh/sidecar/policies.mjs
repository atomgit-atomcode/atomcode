import { createHash } from 'node:crypto'
import { readFileSync, realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, isAbsolute, join, relative } from 'node:path'
import { stepInjectors } from './step-injectors.mjs'
import { fileURLToPath, pathToFileURL } from 'node:url'

// Certify the installed implementation, never just a row or npm package name.
// This digest covers the published time-context entry at 0.2.2-rc.3.
const injectors = new WeakSet()
export async function certifyStepInjector(entry, baseUrl) {
  const name = entry.name
  if (!name || name.startsWith('cordis:')) return
  try {
    const path = name.startsWith('file:') ? fileURLToPath(name) :
      isAbsolute(name) ? name : createRequire(new URL('package.json', baseUrl)).resolve(name)
    const file = realpathSync(path)
    let directory = dirname(file)
    let certificate
    while (dirname(directory) !== directory) {
      try {
        const manifest = JSON.parse(readFileSync(join(directory, 'package.json'), 'utf8'))
        if (manifest.name) {
          certificate = stepInjectors.get(manifest.name)?.get(manifest.version)
          break
        }
      } catch (error) { if (error.code !== 'ENOENT') return }
      directory = dirname(directory)
    }
    if (!certificate || relative(directory, file).split('\\').join('/') !== certificate.entry) return
    if (createHash('sha256').update(readFileSync(file)).digest('hex') !== certificate.sha256) return
    // Conditional exports may resolve differently under Loader. Only the very
    // same imported function object can receive the exemption.
    injectors.add((await import(pathToFileURL(path).href)).apply)
  } catch { /* Unknown implementations retain admission semantics. */ }
}

export function certifiedInjector(fiber) { return injectors.has(fiber?.runtime?.callback) }

function registrationRole(fiber, label) {
  if (label === 'ctx.on("agent/pre-step")' && certifiedInjector(fiber)) return undefined
  return policy.get(label)
}
// These labels are emitted by the pinned Cordis EventsService and ToolsService.
// Guard predicates can depend on arbitrary arguments. Their initial scope in
// the host is therefore every call the owning row can observe.
const policy = new Map([
  ['ctx.on("tools/pre-execute")', 'pre'],
  ['tools.guard()', 'pre'],
  ['ctx.on("tools/execute")', 'execute'],
  ['ctx.on("tools/post-execute")', 'post'],
  ['ctx.on("agent/pre-step")', 'step-admission'],
])

export function policyEffects(fiber) {
  const registrations = new Map()
  function visit(effects) {
    for (const effect of effects) {
      const role = registrationRole(fiber, effect.label)
      if (role) registrations.set(effect, role)
      visit(effect.children)
    }
  }
  if (fiber) visit(fiber.getEffects())
  return registrations
}

export function policyRoles(fiber) {
  return [...new Set(policyEffects(fiber).values())].sort()
}

// Cordis publishes each Loader fiber before apply(). Instrument that instance
// only. Both event subscriptions and tools.guard() use its labeled effect seam.
export function observePolicies(ctx, owners, requirePolicy, rejectAdmission, excluded, admitSteps) {
  const stateFor = () => ({epoch:0, pending:0, failure:undefined})
  const step = stateFor()
  const tools = stateFor()
  const stateOf = role => role === 'step-admission' ? step : tools
  let published = false
  const rows = new Map()
  const watched = new WeakSet()
  ctx.on('internal/plugin', fiber => {
    const row = fiber.entry?.options.id
    const pkg = owners.get(row)
    if (!pkg || !fiber.uid || watched.has(fiber)) return
    watched.add(fiber)
    const effect = fiber.effect
    fiber.effect = function (execute, label) {
      const role = registrationRole(fiber, label)
      if (role && excluded.has(pkg)) return effect.call(this, () => {}, 'rejected bundle registration')
      if (role === 'step-admission' && !admitSteps) {
        tools.epoch++
        rejectAdmission(pkg, row)
        return effect.call(this, () => {}, 'unsupported step admission')
      }
      if (!role) return effect.call(this, execute, label)
      const state = stateOf(role)
      if (!rows.has(row)) rows.set(row, new Map())
      const roles = rows.get(row)
      if (!roles.has(role)) roles.set(role, { live: 0, required: 0 })
      const count = roles.get(role)
      return effect.call(this, () => {
        let dispose
        let removed = false
        let submitted = false
        const activate = () => {
          if (removed || excluded.has(pkg)) return
          dispose = effect.call(this, execute, label)
          count.live++
          if (published) count.required = Math.max(count.required, count.live)
        }
        state.epoch++
        if (published) {
          state.pending++
          Promise.resolve().then(() => {
            if (excluded.has(pkg)) return
            submitted = true
            return requirePolicy({ package: pkg, row, role })
          })
            .then(activate)
            .catch(() => { state.failure = 'Could not publish required DSH policy: ' + row })
            .finally(() => { state.pending-- })
        } else {
          activate()
        }
        return () => {
          state.epoch++
          removed = true
          if (dispose) count.live--
          else if (published && (submitted || !excluded.has(pkg))) count.required = Math.max(count.required, 1)
          return dispose?.()
        }
      }, 'DSH policy registration')
    }
  }, { global: true })
  return {
    publish() {
      if (published) return
      published = true
      for (const roles of rows.values()) for (const count of roles.values()) count.required = count.live
    },
    roles(row) { return [...(rows.get(row) ?? [])].filter(([, count]) => count.live > 0).map(([role]) => role).sort() },
    version(role = 'pre') {
      const state = stateOf(role)
      if (state.failure) throw new Error(state.failure)
      if (state.pending) throw new Error('DSH policy publication pending')
      for (const [row, roles] of rows) {
        for (const [role, count] of roles) {
          if (stateOf(role) === state && count.live < count.required) throw new Error('Required DSH policy changed: ' + row)
        }
      }
      return state.epoch
    },
  }
}
