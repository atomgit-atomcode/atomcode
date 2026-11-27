// Bind the consumer and its host service rows to a private Cordis domain after
// composing profile patches. File names remain stable across process restarts.
import {createHash, randomUUID} from 'node:crypto'
import {join} from 'node:path'
import * as Connection from '@deepseek-ai/dsh-client-connection'
import LocalCredentials from '@deepseek-ai/dsh-credentials-local'
import {createLaunchEnvironmentSnapshot} from '@deepseek-ai/dsh-launch-environment'

import {modelService} from './model.mjs'

export function packageServices(credentialDir, hasConnection, modelGrants, request) {
  const domains = new Map()
  const connections = new Map()
  const hostRows = new Set()
  const credentialFiles = new Map()
  const modelRows = new Map()
  const model = modelService(id => modelRows.get(id),request)
  const hasModel = pkg => Object.hasOwn(modelGrants ?? {},pkg)
  const environment = {apply(ctx) {
    ctx.provide('launchEnvironment',createLaunchEnvironmentSnapshot([]))
  }}
  const credentials = {
    inject:['launchEnvironment'],
    async apply(ctx) {
      const path = credentialFiles.get(ctx.fiber.entry?.options.id)
      if (!path) throw Error('Expected a host-owned credential service row')
      await ctx.plugin(LocalCredentials,{path}).await()
    },
  }
  function bind(ctx, entries, owners) {
    connections.clear()
    hostRows.clear()
    modelRows.clear()
    credentialFiles.clear()
    const packages = new Set()
    function bindRow(row) {
      const pkg = owners.get(row.id)
      if (pkg && (credentialDir || hasConnection(pkg) || hasModel(pkg))) {
        packages.add(pkg)
        if (!domains.has(pkg)) domains.set(pkg,randomUUID())
        const domain = domains.get(pkg)
        row.isolate = {...row.isolate}
        if (hasConnection(pkg)) Object.assign(row.isolate,{connection:domain,'connection.authentication':domain})
        if (hasModel(pkg)) row.isolate.llm = domain
        if (credentialDir) Object.assign(row.isolate,{credentials:domain,launchEnvironment:domain})
      }
      if (row.group && Array.isArray(row.config)) row.config.forEach(bindRow)
    }
    entries.forEach(bindRow)
    ctx.loader.builtins['atomcode-host-connection'] = Connection
    ctx.loader.builtins['atomcode-package-model'] = model
    ctx.loader.builtins['atomcode-package-environment'] = environment
    ctx.loader.builtins['atomcode-package-credentials'] = credentials
    for (const pkg of packages) {
      const domain = domains.get(pkg)
      if (hasConnection(pkg)) {
        connections.set(domain,pkg)
        hostRows.add(domain)
        entries.unshift({id:domain,name:'cordis:atomcode-host-connection',isolate:{connection:domain,'connection.authentication':domain}})
      }
      if (hasModel(pkg)) {
        const id = domain + '-model'
        modelRows.set(id,modelGrants[pkg])
        hostRows.add(id)
        entries.unshift({id,name:'cordis:atomcode-package-model',isolate:{llm:domain}})
      }
      if (credentialDir) {
        const id = domain + '-credentials'
        const environmentId = domain + '-environment'
        hostRows.add(environmentId)
        entries.unshift({id:environmentId,name:'cordis:atomcode-package-environment',isolate:{launchEnvironment:domain}})
        const filename = createHash('sha256').update(pkg).digest('hex') + '.yaml'
        hostRows.add(id)
        credentialFiles.set(id,join(credentialDir,filename))
        entries.unshift({id,name:'cordis:atomcode-package-credentials',isolate:{credentials:domain,launchEnvironment:domain}})
      }
    }
  }
  return {bind,connections,hostRows}
}
