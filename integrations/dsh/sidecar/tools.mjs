import AgentDefaultModel from '@deepseek-ai/dsh-agent-default-model'
import { packageServices } from './package-services.mjs'
import { ClientModuleRegistry } from '@deepseek-ai/dsh-client-modules'
import { Context, FiberState } from '@deepseek-ai/cordis'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { loadProfileDirectory, evaluatePluginCompatibility } from '@deepseek-ai/dsh-app-boot'
import Loader from '@deepseek-ai/cordis-plugin-loader'
import { certifiedInjector, certifyStepInjector, observePolicies, policyEffects, policyRoles } from './policies.mjs'
import {installWebRoutes} from './web-server.mjs'
import {exchange} from './web-exchange.mjs'
import { installDomainStorage } from './storage.mjs'
import { shadowFactory } from './shadow.mjs'
import { preparedCalls } from './prepared.mjs'
import { composeProfile } from './profile.mjs'
import SystemPrompt, { renderPrompt } from '@deepseek-ai/dsh-system-prompt'
import Projections from '@deepseek-ai/dsh-session-projection'
import { ShadowSessionData } from './session-data.mjs'
import Tools, { defineTool, projectToolSchema } from '@deepseek-ai/dsh-tools'
import { ToolStep } from '@deepseek-ai/dsh-tools/pipeline'
import * as NativeRegistry from '@deepseek-ai/dsh-tool-registry-native'

const greet = {
  name: 'atomcode-greet',
  inject: ['tools'],
  apply(owner) {
    owner.tools.register(defineTool({
      name: 'dsh_greet',
      description: 'Greet a person by name.',
      parameters: { name: { type: 'string', required: true, description: 'Person to greet' } },
      output: { schema: { type: 'string' }, render: (_, text) => [{ type: 'text', text }] },
      async execute({ name }) { return 'Hello, ' + name + '!' },
    }))
  },
}

const hostPlugins = {
  'system-prompt': SystemPrompt,
  'tools': Tools,
  'tool-registry-native': NativeRegistry,
  'atomcode-greet': greet,
}

// Third-party layers can only come from a host that has verified trust.
export async function mountProfile(ctx, layers = [], owners = new Map(), onComposed, toolOwners = new WeakMap(), bindServices, registrations = new WeakMap()) {
  // The system prompt records section admissions as session state. A shadow
  // host already provides both services; a standalone host keeps them in memory.
  if (!ctx.get('sessionProjections', false)) {
    if (!ctx.get('sessionData', false)) await ctx.plugin(ShadowSessionData).await()
    await ctx.plugin(Projections).await()
  }
  await ctx.plugin(Loader).await()
  class ProfileTools extends Tools {
    register(definition) {
      const dispose = super.register(definition)
      // Registering the same definition again replaces the registration a selection captured.
      registrations.set(definition, {})
      const pkg = owners.get(this.ctx.fiber.entry?.options.id)
      // A shared definition cannot establish which package produced this call.
      if (!toolOwners.has(definition)) toolOwners.set(definition, pkg)
      else if (toolOwners.get(definition) !== pkg) toolOwners.set(definition, undefined)
      return dispose
    }
  }
  Object.assign(ctx.loader.builtins, hostPlugins, {tools:ProfileTools})
  const hostRows = Object.keys(hostPlugins).map(id => ({
    id, name: 'cordis:' + id,
    ...(id === 'system-prompt' ? { config: { includeHarnessIdentity: false } } : {}),
  }))
  async function applyLayers(excluded) {
    const admitted = layers.filter(layer => !excluded.has(layer.packageName)).map(layer =>
      layer.approvedModules ? {...layer, approvedModules:layer.approvedModules.filter(pkg => !excluded.has(pkg))} : layer)
    const {entries, rejected, owners: nextOwners} = composeProfile(hostRows, admitted)
    owners.clear()
    for (const [id, name] of nextOwners) owners.set(id, name)
    async function certify(entries) {
      for (const entry of entries) {
        if (owners.has(entry.id)) await certifyStepInjector(entry, ctx.baseUrl)
        if (entry.group && Array.isArray(entry.config)) await certify(entry.config)
      }
    }
    await certify(entries)
    bindServices?.(entries, owners)
    await ctx.loader.root.update(entries)
    await ctx.loader.await()
    for (const {id} of hostRows) {
      if (ctx.loader.resolve(id)?.fiber?.state !== FiberState.ACTIVE) {
        throw new Error('Required DSH host row failed: ' + id)
      }
    }
    return rejected
  }
  onComposed?.(applyLayers)
  return applyLayers(new Set())
}

export async function createToolHost(ctx = new Context(), { profileDir, credentialDir, modelGrants, trustedBundles = [], shadowSession, commandCatalog, stepAdmission, userQuestions, userApproval, defaultDirectory, defaultModel, filesystemReads, filesystemCreates, filesystemReplaces, filesystemWrites, filesystemDeletes, filesystemMoves, filesystemWatch, shellBatch, domainStorage, webRouteDigests } = {}, requirePolicy, requestHost) {
  ctx.baseUrl = new URL('.', import.meta.url).href
  let layers = []
  const rejected = []
  const webBundles = new Set()
  if (trustedBundles.length) {
    const approved = new Set(trustedBundles)
    const profile = loadProfileDirectory('atomcode', profileDir, join(profileDir, 'package.json'))
    rejected.push(...profile.skippedBundles.filter(entry => approved.has(entry.packageName)))
    layers = profile.layers.filter(layer => {
      if (!approved.has(layer.packageName)) return false
      const manifest = JSON.parse(readFileSync(join(layer.packageDir, 'package.json'), 'utf8'))
      const issue = evaluatePluginCompatibility(manifest)
      if (!issue) {
        if (manifest.dsh?.client?.platform === 'web') webBundles.add(layer.packageName)
        return true
      }
      rejected.push({ packageName: layer.packageName, reason: 'Incompatible DSH requirements: ' + JSON.stringify(issue.requirements) })
      return false
    })
    if (profile.patches.length) layers.push({
      packageName: 'cordis.patch.yml', patches: profile.patches,
      approvedModules: layers.map(layer => layer.packageName),
    })
    ctx.baseUrl = pathToFileURL(profileDir).href + '/'
  }
  // Loader rows resolve services in the same Cordis domain as the factory.
  // Each host still has its own session store, projections and registry.
  const hasDomainStorage = domainStorage === true && trustedBundles.length > 0 && Boolean(requestHost)
  if (hasDomainStorage) ctx = await installDomainStorage(ctx, requestHost)
  let attachShadow
  if (shadowSession && requestHost && trustedBundles.length) {
    ctx = ctx.isolate('sessionData').isolate('sessions').isolate('sessionProjections').isolate('agents').isolate('commands')
    if (defaultModel) {
      ctx = ctx.isolate('agentDefaultModel')
      await ctx.plugin(AgentDefaultModel,defaultModel).await()
    }
    if (defaultDirectory) ctx = ctx.isolate('workingDirectory')
    if (filesystemReads === true) ctx = ctx.isolate('fs')
    if (shellBatch) ctx = ctx.isolate('shell')
    if (userApproval) ctx = ctx.isolate('approval')
    if (userQuestions) ctx = ctx.isolate('userQuestions')
    attachShadow = await shadowFactory(ctx, shadowSession, requestHost, commandCatalog === true, userQuestions === true, userApproval === true, defaultDirectory, filesystemReads === true, filesystemCreates === true, filesystemReplaces === true, filesystemWrites === true, filesystemDeletes === true, filesystemMoves === true, filesystemWatch === true, shellBatch === true)
  }
  const admitSteps = Boolean(attachShadow && stepAdmission === true)
  const owners = new Map()
  let policies
  const unsupported = new Map()
  const connections = shadowSession && requestHost ? webRouteDigests : undefined
  const services = packageServices(credentialDir, pkg => webBundles.has(pkg) && Object.hasOwn(connections ?? {},pkg), modelGrants, requestHost)
  let routes
  if (connections && webBundles.size) {
    ctx = ctx.isolate('webServer')
    routes = await installWebRoutes(ctx, fiber => {
      const id = fiber.entry?.options.id
      const pkg = services.connections.get(id) ?? owners.get(id)
      return webBundles.has(pkg) && Object.hasOwn(connections,pkg) && !unsupported.has(pkg) ? pkg : undefined
    }, fiber => services.connections.has(fiber.entry?.options.id))
  }
  let recompose, reconciling
  let settled = 0
  let mounted = false
  function rejectAdmission(pkg, row) {
    if (unsupported.has(pkg)) return
    unsupported.set(pkg, { packageName: pkg, reason: row + ' needs step-admission support (P2)' })
    if (mounted) void reconcile().catch(() => {}) // RPC callers also await the barrier.
  }
  const toolOwners = new WeakMap()
  const registrations = new WeakMap()
  let layerRejections = await mountProfile(ctx, layers, owners, applyLayers => {
    recompose = applyLayers
    policies = observePolicies(ctx, owners, requirePolicy, rejectAdmission, unsupported, admitSteps)
  }, toolOwners, (entries, owners) => services.bind(ctx,entries,owners), registrations)
  async function reconcile() {
    if (settled === unsupported.size) return
    if (!reconciling) {
      reconciling = Promise.resolve().then(async () => {
        while (settled < unsupported.size) {
          const excluded = new Set(unsupported.keys())
          layerRejections = await recompose(excluded)
          settled = excluded.size
        }
      }).finally(() => { reconciling = undefined })
    }
    await reconciling
  }
  for (const [row, pkg] of owners) {
    if (!admitSteps && policyRoles(ctx.loader.store[row]?.fiber).includes('step-admission')) rejectAdmission(pkg, row)
  }
  mounted = true
  await reconcile()
  let shadowCreation
  const states = {
    [FiberState.ACTIVE]: 'active', [FiberState.PENDING]: 'pending', [FiberState.FAILED]: 'failed',
    [FiberState.LOADING]: 'loading', [FiberState.DISPOSED]: 'disposed', [FiberState.UNLOADING]: 'unloading',
  }
  const profileStatus = () => ({
    rejected: [...rejected, ...layerRejections, ...unsupported.values()],
    rows: Object.keys(ctx.loader.store).filter(id => !Object.hasOwn(hostPlugins, id) && !services.hostRows.has(id)).map(id => {
      const entry = ctx.loader.resolve(id)
      const roles = [...new Set([...policyRoles(entry.fiber), ...policies.roles(id)])].sort()
      const missing = entry.fiber?.state === FiberState.PENDING
        ? Object.keys(entry.fiber.inject).filter(name => !entry.fiber._store[name]).sort()
        : []
      return { id, packageName: owners.get(id), state: states[entry.fiber?.state] ?? 'inactive', ...(missing.length ? { missing } : {}), ...(roles.length ? { requiredPolicies: roles } : {}) }
    }),
  })

  // The host certified these concrete policy registrations at activation.
  // A same-role replacement cannot authorize a call prepared under its predecessor.
  const required = new Map()
  for (const id of owners.keys()) {
    const effects = policyEffects(ctx.loader.store[id]?.fiber)
    const tracked = new Set(policies.roles(id))
    const untracked = [...effects].filter(([, role]) => !tracked.has(role))
    if (untracked.length) required.set(id, new Map(untracked))
  }
  function checkRequiredPolicies(step = false) {
    const epoch = policies.version(step ? 'step-admission' : 'pre')
    for (const [id, expected] of required) {
      const live = policyEffects(ctx.loader.store[id]?.fiber)
      for (const [registration, role] of expected) {
        if ((role === 'step-admission') === step && !live.has(registration)) throw new Error('Required DSH policy changed: ' + id)
      }
    }
    return epoch
  }

  const prepared = preparedCalls(ctx, policies)
  // Optional injection has its own budget inside the host RPC deadline.
  // A never-settling injector must not build up a new promise every step.
  let stalledPrompt
  async function promptForStep() {
    const timeout = 'DSH prompt assembly timed out'
    if (stalledPrompt) return { promptError: timeout }
    const assembly = Promise.resolve().then(async () => ({ prompt: renderPrompt(await ctx.systemPrompt.assemble({})) }))
      .catch(error => ({ promptError: String(error.message ?? error) }))
    let timer
    try {
      return await Promise.race([assembly, new Promise(resolve => {
        timer = setTimeout(() => {
          stalledPrompt = assembly
          void assembly.then(() => { if (stalledPrompt === assembly) stalledPrompt = undefined })
          resolve({ promptError: timeout })
        }, 1000)
      })])
    } finally { clearTimeout(timer) }
  }
  let catalogRevision = 1
  ctx.on('tools/change', () => { catalogRevision++ })
  // The Rust toolbox mounts one dispatcher per name. The request's resolved
  // selection supplies the schema and implementation for its particular agent.
  const schemasOf = agent => ctx.tools.getAll(agent).map(definition => projectToolSchema(definition, false))
  function catalogSchemas() {
    const global = schemasOf()
    if (!attachShadow) return global
    const schemas = new Map(global.map(tool => [tool.name, tool]))
    for (const agent of attachShadow.agents()) {
      for (const tool of schemasOf(agent)) {
        if (!schemas.has(tool.name)) schemas.set(tool.name, tool)
      }
    }
    return [...schemas.values()]
  }
  // One model step declares the entries it captured. A declared entry stays
  // callable only while the agent's root still offers that exact definition.
  function toolSelection(step, agent) {
    const declared = name => step.declarations.find(definition => definition.name === name)
    const captured = new Map(step.declarations.map(definition => [definition, registrations.get(definition)]))
    return {
      step,
      get: declared,
      has(name) {
        const definition = declared(name)
        return definition !== undefined && ctx.tools.get(name, agent) === definition &&
          registrations.get(definition) === captured.get(definition)
      },
      dispose() {},
    }
  }
  let browserRegistry
  let nextInstance = 0
  let nextSet = 0
  const sets = new Map()
  return async function dispatch(method, params, signal, request) {
    await reconcile()
    switch (method) {
      case 'initialize':
        if (params.bridgeProtocol !== 1) throw new Error('Unsupported DSH bridge protocol')
        policies.publish()
        return { bridgeProtocol: 1, profile: profileStatus(), capabilities: [...(routes ? ['browser.routes'] : []), ...(hasDomainStorage ? ['storage.domain-kv'] : []), ...(attachShadow ? [...(shellBatch === true ? ['shell.batch'] : []), ...(defaultDirectory ? ['workingDirectory.read'] : []), ...(filesystemReads === true ? ['fs.stat','fs.lstat','fs.list-dir','fs.read-bytes',...(filesystemWatch === true ? ['fs.watch'] : []),...(filesystemMoves === true ? ['fs.move-file'] : []),...(filesystemDeletes === true ? ['fs.delete-file'] : []),...(filesystemWrites === true ? ['fs.write-text'] : []),...(filesystemCreates === true ? ['fs.create-if-absent'] : []),...(filesystemReplaces === true ? ['fs.replace-if-version','fs.edit-text','fs.patch-text'] : []),'fs.read-text','fs.stream-text.bounded'] : []), ...(userApproval ? ['approval.once'] : []), ...(userQuestions ? ['userQuestions.blocking'] : []), ...(admitSteps ? ['agent.step-admission'] : []), 'commands.scoped', 'agent.members', 'agent.turn-stopping', ...(Object.keys(ctx.loader.store).some(id => certifiedInjector(ctx.loader.resolve(id)?.fiber)) ? ['agent.pre-step'] : []), 'agent.inbox.next-step', 'agent.followup', 'agent.steer', 'agent.inject', 'session.extension-facts', 'session.fact-barrier'] : []), 'tools.standalone', 'tools.instance-bound', 'tools.prepare', 'tools.native-wrapper', 'profile.reject-step-admission', 'policy.publish', 'step.contributions', 'tools.catalog', 'prompt.sections'] }
      case 'browser/exchange': {
        const {session,packageName,digest} = params
        if (!routes || session !== shadowSession || !webBundles.has(packageName) || unsupported.has(packageName) ||
            !Object.hasOwn(webRouteDigests,packageName) || typeof digest !== 'string' || digest !== webRouteDigests[packageName]) {
          throw Error('Plugin route binding is unavailable')
        }
        return exchange(ctx,routes,params,signal,requestHost)
      }
      case 'session/page':
      case 'session/follow': {
        if (!attachShadow || params.session !== shadowSession) throw Error('Shadow history unavailable')
        const {packageName,digest} = params
        function checkReader() {
          const mounted = [...owners].some(([id,pkg]) => {
            if (pkg !== packageName) return false
            const entry = ctx.loader.resolve(id)
            return entry?.fiber && !entry.disabled && entry.fiber.state !== FiberState.FAILED
          })
          if (!mounted || !webBundles.has(packageName) || unsupported.has(packageName) ||
              typeof digest !== 'string' || webRouteDigests?.[packageName] !== digest)
            throw Error('Session reader was withdrawn')
        }
        checkReader()
        if (method === 'session/page') {
          const page = await attachShadow.readHistory(params,signal)
          checkReader()
          return page
        }
        if (typeof params.exchangeId !== 'string' || !params.exchangeId) throw Error('Missing session exchange')
        return attachShadow.readHistory(params,signal,(frame,lifetime) => {
          checkReader()
          return requestHost('browser/response',{exchangeId:params.exchangeId,data:frame},lifetime)
        })
      }
      case 'browser/modules': {
        if (!shadowSession || params.session !== shadowSession) throw Error('Obsolete browser session')
        if (!browserRegistry) {
          const fiber = ctx.plugin(ClientModuleRegistry)
          browserRegistry = fiber.await().then(() => ctx.clientModules).catch(async error => {
            browserRegistry = undefined
            await fiber.dispose()
            throw error
          })
        }
        const registry = await browserRegistry
        const active = new Set([...owners].filter(([id]) => {
          const entry = ctx.loader.resolve(id)
          return entry?.fiber && !entry.disabled && entry.fiber.state !== FiberState.FAILED
        }).map(([,pkg]) => pkg))
        // The client module graph owns web membership. Rust independently checks
        // the selected package, its manifest and the bytes before releasing code.
        const names = new Set(registry.graph().entries.map(row => row.id))
        // Without Node internals the upstream registry looks up package.json
        // via exports. A bundle may keep that manifest private. Its loaded
        // profile layer already identifies the owning manifest.
        if (!ctx.loader.internal) for (const name of webBundles) names.add(name)
        return [...names].filter(name => active.has(name) && trustedBundles.includes(name) && !unsupported.has(name))
      }
      case 'commands/list':
      case 'commands/execute':
      case 'agent/turnStopping':
      case 'agent/preStep':
        if (!attachShadow) throw new Error('Shadow agent unavailable')
        if (params.session === shadowSession && !shadowCreation) {
          shadowCreation = attachShadow.attach()
          shadowCreation.catch(() => {}) // agent/attach reports the failure to the host.
        }
        if (method === 'commands/list') return attachShadow.listCommands(params, signal)
        if (method === 'commands/execute') return attachShadow.executeCommand(params, signal)
        if (method === 'agent/turnStopping') return attachShadow.turnStopping(params, signal)
        if (!admitSteps) return attachShadow.preStep(params, signal)
        const epoch = checkRequiredPolicies(true)
        const decision = await attachShadow.preStep(params, signal)
        if (epoch !== checkRequiredPolicies(true)) throw new Error('DSH policies changed during step admission')
        return decision
      case 'agent/attach': {
        if (!attachShadow) throw new Error('Shadow agent unavailable')
        shadowCreation ??= attachShadow.attach()
        await shadowCreation
        return null
      }
      case 'agent/attachMember':
        if (!attachShadow || typeof params.session !== 'string' || !params.session || params.session === shadowSession) throw new Error('Invalid member session')
        await attachShadow.attach(params.session, params.notifyDriveWait === true)
        return null
      case 'agent/detachMember':
        if (!attachShadow || typeof params.session !== 'string' || params.session === shadowSession) throw new Error('Invalid member session')
        for (const [id, set] of sets) {
          if (set.session === params.session) {
            prepared.release(set)
            set.selection.dispose()
            sets.delete(id)
          }
        }
        await attachShadow.detach(params.session)
        return null
      case 'prompt/sections': {
        const before = unsupported.size
        const text = renderPrompt(await ctx.systemPrompt.assemble({}))
        await reconcile()
        return before === unsupported.size ? text : ''
      }
      case 'step/contributions': {
        const catalog = params.revision === catalogRevision ? null : { revision: catalogRevision, tools: catalogSchemas() }
        const before = unsupported.size
        const prompt = await promptForStep()
        await reconcile()
        // Discard a prompt or schema assembled while a now-rejected bundle was active.
        if (before !== unsupported.size) {
          return {catalog:{revision:catalogRevision, tools:catalogSchemas()}, profile:profileStatus()}
        }
        return {catalog, ...prompt, ...(unsupported.size ? {profile:profileStatus()} : {})}
      }
      case 'tools/catalog':
        return params.revision === catalogRevision ? null : { revision: catalogRevision, tools: catalogSchemas() }
      case 'tools/resolve': {
        const agent = params.session ? attachShadow?.agentFor(params.session) : undefined
        signal.throwIfAborted()
        const selection = toolSelection(ToolStep.capture(ctx.tools, agent), agent)
        const toolSetId = ++nextSet
        const instances = new Map()
        const tools = selection.step.declarations.map(definition => projectToolSchema(definition, false)).map(schema => {
          const toolInstanceId = ++nextInstance
          instances.set(toolInstanceId, schema.name)
          return { ...schema, toolInstanceId }
        })
        sets.set(toolSetId, { session:params.session, agent, selection, instances, usedCalls: new Set(), toolOwners })
        return { toolSetId, tools }
      }
      case 'tools/release':
        prepared.release(sets.get(params.toolSetId))
        sets.get(params.toolSetId)?.selection.dispose()
        sets.delete(params.toolSetId)
        return null
      case 'tool/discard':
        await prepared.reject(params.preparedId)
        return null
      case 'tool/dispatch': {
        checkRequiredPolicies()
        const run = () => prepared.run(params.preparedId, signal, { grantId: params.grantId, includePresentation: params.includePresentation, request })
        const result = attachShadow ? await attachShadow.run({callId: prepared.callId(params.preparedId)}, run, prepared.factsThrough(params.preparedId), prepared.session(params.preparedId), signal) : await run()
        checkRequiredPolicies()
        return result
      }
      case 'hook/toolPreExecute':
      case 'tool/prepare': {
        checkRequiredPolicies()
        const selected = sets.get(params.toolSetId)
        if (!selected) throw new Error('Expired DSH tool selection')
        const { selection: toolSet, instances } = selected
        const native = method === 'hook/toolPreExecute'
        const name = native ? params.name : instances.get(params.toolInstanceId)
        // DSH's selection rechecks the exact registration even when the same
        // definition object is unregistered and mounted a second time.
        if (typeof name !== 'string' || !name || (!native && !toolSet.has(name))) throw new Error('Expired DSH tool instance')
        if (typeof params.callId !== 'string' || !params.callId) throw new Error('Missing DSH call identity')
        if (selected.usedCalls.has(params.callId)) throw new Error('DSH call already executed')
        signal.throwIfAborted()
        selected.usedCalls.add(params.callId)
        const prepare = () => prepared.prepare(selected, name, params, signal, native)
        if (!attachShadow) return prepare()
        const result = await attachShadow.run({callId: params.callId}, prepare, 0, selected.session, signal)
        prepared.confirmPreparation(result.preparedId, result.factsThrough)
        return result
      }
      default:
        throw new Error('Unknown DSH bridge method: ' + method)
    }
  }
}
