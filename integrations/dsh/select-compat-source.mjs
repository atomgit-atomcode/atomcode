// Select a release in the disposable upstream clone used by the CI matrix.
import {execFileSync} from 'node:child_process'
import {realpathSync} from 'node:fs'
import {pathToFileURL} from 'node:url'

const name = '@deepseek-ai/dsh'
const registry = 'https://registry.npmjs.org'
const releaseVersion = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/

function parseVersion(version) {
  const match = typeof version === 'string' && releaseVersion.exec(version)
  if (!match || match[1]?.split('.').some(id => /^0\d+$/.test(id))) return null
  return {prerelease:match[1]}
}

export function selectSource(repo,channel,pin,publication) {
  if (!repo || !['pinned','latest','preview'].includes(channel) || !/^[a-f0-9]{40}$/.test(pin))
    throw Error('Expected a disposable source checkout, pinned/latest/preview, and a full commit ID')
  const git = (...args) => execFileSync('git',['-C',repo,...args],{encoding:'utf8'}).trim()
  let ref = pin, selectedBy = 'product-pin', version, npm = null
  if (channel !== 'pinned') {
    if (publication?.name !== name) throw Error('Unexpected registry package')
    const tags = publication['dist-tags']
    const label = channel === 'latest' ? 'latest' : ['next','rc'].find(key => parseVersion(tags?.[key])?.prerelease)
    if (label) {
      selectedBy = 'npm:' + label
      version = tags?.[label]
    } else {
      selectedBy = 'git:release-candidate'
      const candidates = git('tag','--sort=-version:refname','--list','dsh-v*-rc.*').split('\n')
      version = candidates.map(tag => tag.slice('dsh-v'.length))
        .find(value => /^rc\.\d+$/.test(parseVersion(value)?.prerelease ?? ''))
    }
    if (!parseVersion(version)) throw Error('No usable upstream version for ' + channel)
    const manifest = publication.versions?.[version]
    if (manifest || label) {
      if (manifest?.version !== version || !manifest.dist?.integrity)
        throw Error('Missing npm release metadata for ' + version)
      npm = {registry,package:name,version,integrity:manifest.dist.integrity,gitHead:manifest.gitHead ?? null}
    }
    ref = 'refs/tags/dsh-v' + version
  }
  const commit = git('rev-parse','--verify',ref+'^{commit}')
  const source = JSON.parse(git('show',commit+':apps/cli/package.json'))
  if (source.name !== name || !parseVersion(source.version)) throw Error('Unexpected DSH source package')
  const actual = source.version
  if (version && version !== actual) throw Error('DSH source tag and package version disagree')
  if (npm?.gitHead != null && npm.gitHead !== commit)
    throw Error(`DSH ${ref} resolves to ${commit}, but npm gitHead for ${version} is ${npm.gitHead}`)
  git('checkout','--detach',commit)
  return {channel,selectedBy,ref,version:actual,commit,npm}
}

if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  const [repo,channel,pin] = process.argv.slice(2)
  let publication
  if (channel === 'latest' || channel === 'preview') {
    // Read the tag and its release metadata from the same registry snapshot.
    const response = await fetch(registry + '/' + encodeURIComponent(name),{signal:AbortSignal.timeout(30000)})
    if (!response.ok) throw Error('DSH registry lookup returned HTTP ' + response.status)
    publication = await response.json()
  }
  console.log(JSON.stringify(selectSource(repo,channel,pin,publication),null,2))
}
