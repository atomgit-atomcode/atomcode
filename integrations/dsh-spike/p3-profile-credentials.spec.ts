import { Context } from '@deepseek-ai/cordis'
import { credentialRef } from '@deepseek-ai/dsh-credentials'
import LocalCredentials from '@deepseek-ai/dsh-credentials-local'
import { createLaunchEnvironmentSnapshot } from '@deepseek-ai/dsh-launch-environment'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { expect, it, onTestFinished, vi } from 'vitest'

it('persists explicitly stored plugin credentials without importing launch secrets', async () => {
  const folder = await mkdtemp(join(tmpdir(),'dsh-profile-credentials-'))
  const root = new Context()
  onTestFinished(async () => {
    try { await root.fiber.dispose() } finally { await rm(folder,{recursive:true,force:true}); vi.unstubAllEnvs() }
  })
  const ref = credentialRef('ATOMCODE_FIXTURE_SECRET')
  vi.stubEnv(ref,'host-only-fixture')
  async function open(file: string) {
    const ctx = root.isolate('credentials').isolate('launchEnvironment')
    ctx.provide('launchEnvironment',createLaunchEnvironmentSnapshot([]))
    const row = ctx.plugin(LocalCredentials,{path:join(folder,file),watch:false})
    await row.await()
    return {provider:ctx.credentials,row}
  }
  const first = await open('first.yaml')
  expect(await first.provider.resolve(ref)).toBeUndefined()
  await first.provider.set(ref,'explicit-plugin-fixture')
  await first.row.dispose()
  const reopened = await open('first.yaml')
  expect((await reopened.provider.resolve(ref))?.value).toBe('explicit-plugin-fixture')
  const other = await open('other.yaml')
  expect(await other.provider.resolve(ref)).toBeUndefined()
  await reopened.provider.unset(ref)
  expect(await reopened.provider.resolve(ref)).toBeUndefined()
})
