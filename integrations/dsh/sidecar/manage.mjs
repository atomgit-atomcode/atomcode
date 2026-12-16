// One-shot management process. Keep user rows out of this Loader, including on reload.
import { readFile } from 'node:fs/promises'
import { marketInstallTarget, parseMarketIndex } from '@deepseek-ai/dsh-plugin-market-index'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import semver from 'semver'
import { Context } from '@deepseek-ai/cordis'
import Loader from '@deepseek-ai/cordis-plugin-loader'
import { initProfile } from '@deepseek-ai/dsh-app-boot'
import PluginManager, { parseInstallSpec, pinnedGitOrigin } from '@deepseek-ai/dsh-plugin-manager'

async function main([operation, dir, spec, ...approvedBuilds]) {
  const [major, minor] = process.versions.node.split('.').map(Number)
  if (major < 24 || (major === 24 && minor < 9)) throw new Error('DSH requires Node >=24.9')
  if (operation === 'index' || operation === 'targets') {
    const url = new URL(spec)
    let document
    if (url.protocol === 'file:') {
      document = JSON.parse(await readFile(url, 'utf8'))
    } else {
      if (url.protocol !== 'https:' || url.username || url.password) throw new Error('Expected an HTTPS index URL')
      const response = await fetch(url, { signal: AbortSignal.timeout(10000), redirect: 'error' })
      if (!response.ok) throw new Error('Index request failed: HTTP ' + response.status)
      document = await response.json()
    }
    const index = parseMarketIndex(document, url.href)
    const targets = index.plugins.flatMap(plugin => plugin.versions.map(version => ({
      name: plugin.name, version: version.version, ...marketInstallTarget(plugin.name, version),
    })))
    console.log(JSON.stringify(operation === 'index' ? index : targets, null, 2))
    return
  }
  const parsed = parseInstallSpec(spec)
  if (parsed.kind === 'git' && operation === 'install') {
    if (!parsed.spec.startsWith('git+https://') || !pinnedGitOrigin(parsed.spec)) {
      throw new Error('Git installs require git+https and a full commit SHA')
    }
    const url = new URL(parsed.spec.slice(4))
    if (url.username || url.password || url.search) throw new Error('Git source must not contain credentials or a query')
  } else if (parsed.kind !== 'registry') {
    throw new Error('Expected an npm package or a commit-pinned Git install')
  }
  if (approvedBuilds.length && operation !== 'install') throw new Error('Build approval applies to installation only')
  if (parsed.range && !semver.validRange(parsed.range) && !/^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(parsed.range)) {
    throw new Error('Expected a registry version, range, or dist-tag')
  }
  if (operation !== 'install' && operation !== 'uninstall') throw new Error('Unknown DSH management operation')
  if (operation === 'uninstall' && parsed.range) throw new Error('Uninstall takes a package name')
  initProfile(dir, [])
  const ctx = new Context()
  try {
    ctx.baseUrl = pathToFileURL(dir).href + '/'
    ctx.provide('profileContext', {
      name: 'atomcode', dir, patchPath: join(dir, 'cordis.patch.yml'), cwd: dir,
      home: join(dir, '../..'), installAnchor: fileURLToPath(new URL('../package.json', import.meta.url)),
      startedBundles: [], overlayPaths: [], telemetryDisabledEnv: undefined,
    })
    await ctx.plugin(Loader).await()
    const registry = new URL(process.env.ATOMCODE_DSH_SELECTED_REGISTRY || 'https://registry.npmjs.org/')
    if (registry.protocol !== 'https:' || registry.username || registry.password || registry.search || registry.hash) {
      throw new Error('Expected an HTTPS registry without credentials, query or fragment')
    }
    await ctx.plugin(PluginManager, { registry: registry.href, fallbackRegistries: [] }).await()
    const result = operation === 'install'
      ? await ctx.pluginManager.installBundle(parsed.spec, { enabled: true, saveExact: true, approvedBuilds })
      : await ctx.pluginManager.removeBundle(parsed.name)
    if (!['applied', 'restart-required'].includes(result.application)) {
      const details = [result.error?.code, result.error?.diagnostic, result.packageResult?.output,
        result.pendingBuilds?.length && 'Pending build approvals: ' + result.pendingBuilds.join(', ')]
      throw new Error(details.filter(Boolean).join('\n') || result.application)
    }
    console.log(operation === 'install'
      ? 'Installed ' + (parsed.name ?? parsed.spec) + (result.version ? '@' + result.version : '') + ' in the DSH profile.'
      : 'Removed ' + parsed.name + ' from the DSH profile.')
  } finally {
    await ctx.fiber.dispose()
  }
}
main(process.argv.slice(2)).catch(error => {
  console.error(String(error.message ?? error))
  process.exitCode = 1
})
