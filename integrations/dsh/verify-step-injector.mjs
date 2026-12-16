// Supply a temporary npm prefix containing @deepseek-ai/dsh-time-context@0.2.2-rc.3.
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { certifyStepInjector, policyRoles } from './sidecar/policies.mjs'

const anchor = join(process.argv[2], 'package.json')
const resolve = createRequire(anchor).resolve
const load = name => import(pathToFileURL(resolve(name)).href)
const { Context } = await load('@deepseek-ai/cordis')
const time = await load('@deepseek-ai/dsh-time-context')
const ctx = new Context()
try {
  ctx.provide('agents', {})
  ctx.provide('sessionProjections', {register() { return Promise.resolve() }})
  const fiber = ctx.plugin(time, {})
  await fiber.await()
  assert.deepEqual(policyRoles(fiber), ['step-admission'])
  await certifyStepInjector({name:resolve('@deepseek-ai/dsh-time-context')}, pathToFileURL(anchor))
  assert.deepEqual(policyRoles(fiber), [])
  const unknown = ctx.plugin({name:time.name, apply(owner) {
    owner.on('agent/pre-step', () => ({kind:'reject'}))
  }})
  await unknown.await()
  assert.deepEqual(policyRoles(unknown), ['step-admission'])
  console.log('Certified published time-context; same-name unknown listener retained admission.')
} finally {
  await ctx.fiber.dispose()
}
