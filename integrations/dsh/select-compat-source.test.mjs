import assert from 'node:assert/strict'
import {execFileSync} from 'node:child_process'
import {mkdirSync,mkdtempSync,rmSync,writeFileSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {test} from 'node:test'
import {selectSource} from './select-compat-source.mjs'

test('identify the exact source across release channels before changing the checkout', t => {
  const repo = mkdtempSync(join(tmpdir(),'dsh-source-'))
  t.after(() => rmSync(repo,{recursive:true,force:true}))
  const git = (...args) => execFileSync('git',['-C',repo,...args],{encoding:'utf8'}).trim()
  git('init','--quiet')
  mkdirSync(join(repo,'apps/cli'),{recursive:true})
  function release(version) {
    writeFileSync(join(repo,'apps/cli/package.json'),JSON.stringify({name:'@deepseek-ai/dsh',version}))
    git('add','apps/cli/package.json')
    git('-c','user.name=fixture','-c','user.email=fixture@example.invalid','commit','--quiet','-m',version)
    git('tag','dsh-v'+version)
    return git('rev-parse','HEAD')
  }
  const stable = release('1.0.0')
  release('1.1.0-rc.9')
  const preview = release('1.1.0-rc.10')
  const publication = {name:'@deepseek-ai/dsh','dist-tags':{latest:'1.0.0',next:'1.1.0-rc.10'},versions:{
    '1.0.0':{version:'1.0.0',dist:{integrity:'stable-integrity'},gitHead:stable},
    '1.1.0-rc.10':{version:'1.1.0-rc.10',dist:{integrity:'preview-integrity'}},
  }}
  assert.equal(selectSource(repo,'pinned',stable).commit,stable)
  const latest = selectSource(repo,'latest',stable,publication)
  assert.equal(latest.selectedBy,'npm:latest')
  assert.equal(latest.npm.gitHead,stable)
  const candidate = selectSource(repo,'preview',stable,publication)
  assert.equal(candidate.selectedBy,'npm:next')
  assert.equal(candidate.npm.gitHead,null)
  assert.equal(candidate.npm.integrity,'preview-integrity')
  assert.equal(candidate.commit,preview)

  publication.versions['1.0.0'].gitHead = preview
  assert.throws(() => selectSource(repo,'latest',stable,publication),/gitHead/)
  assert.equal(git('rev-parse','HEAD'),preview)
  delete publication['dist-tags'].next
  delete publication.versions['1.1.0-rc.10']
  const unpublished = selectSource(repo,'preview',stable,publication)
  assert.equal(unpublished.selectedBy,'git:release-candidate')
  assert.equal(unpublished.commit,preview)
  assert.equal(unpublished.npm,null)

  // A hyphen in stable build metadata does not turn next into a prerelease.
  const rebuilt = release('1.1.1+build-12')
  publication['dist-tags'].latest = publication['dist-tags'].next = '1.1.1+build-12'
  publication.versions['1.1.1+build-12'] = {version:'1.1.1+build-12',dist:{integrity:'rebuilt'},gitHead:rebuilt}
  assert.equal(selectSource(repo,'latest',stable,publication).commit,rebuilt)
  assert.equal(selectSource(repo,'preview',stable,publication).commit,preview)
  const gitCandidate = release('1.2.0-rc.1+build-3')
  assert.equal(selectSource(repo,'preview',stable,publication).commit,gitCandidate)
  publication['dist-tags'].rc = '1.1.0-rc.10'
  assert.throws(() => selectSource(repo,'preview',stable,publication),/Missing npm release metadata/)
})
