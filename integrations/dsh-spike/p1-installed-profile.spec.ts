// DSH_INSTALLED_PROFILE points to a disposable profile with these npm packages installed.
import { mkdtempSync, mkdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { expect, it, onTestFinished, vi } from 'vitest'
import { Context, FiberState } from '@deepseek-ai/cordis'
import { createToolHost, mountProfile } from './sidecar/tools.mjs'
import { loadProfileDirectory } from '../../packages/boot/app-boot/src/profile.ts'

const installed = process.env.DSH_INSTALLED_PROFILE
it.skipIf(!installed)('loads published bundle patches and tracks their actual Loader fibers until deselected', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'atomcode-dsh-profile-'))
  onTestFinished(() => rmSync(dir, { recursive: true, force: true }))
  const bundles = ['dsh-integrations-plugin', 'dsh-devkit-plugin']
  mkdirSync(join(dir, 'node_modules'))
  for (const name of bundles) {
    symlinkSync(realpathSync(join(installed!, 'node_modules', name)), join(dir, 'node_modules', name), 'dir')
  }
  const anchor = join(dir, 'package.json')
  const select = (names: string[]) => {
    writeFileSync(anchor, JSON.stringify({ name: 'probe', dsh: { profile: { bundles: names } } }))
    const profile = loadProfileDirectory('atomcode', dir, anchor)
    expect(profile.skippedBundles).toEqual([])
    return profile.layers
  }
  select(bundles)
  for (const trustedBundles of [[], bundles]) {
    const sidecar = new Context()
    onTestFinished(() => sidecar.fiber.dispose())
    const dispatch = await createToolHost(sidecar, { profileDir: dir, trustedBundles, shadowSession:"lead" })
    const handshake = await dispatch('initialize', { bridgeProtocol: 1 }, new AbortController().signal)
    const catalog = () => dispatch('browser/modules',{session:'lead'},new AbortController().signal)
    expect(await catalog()).toEqual(trustedBundles.length ? expect.arrayContaining(['dsh-devkit-plugin']) : [])
    await expect(dispatch('browser/modules',{session:'another'},new AbortController().signal)).rejects.toThrow('Obsolete browser session')
    expect(handshake.profile).toEqual({ rejected: [], rows: trustedBundles.length ? [
      { id: 'integrations', packageName: bundles[0], state: 'active' }, { id: 'devkit', packageName: bundles[1], state: 'pending', missing: ['commands', 'fs', 'shell', 'workingDirectory'] },
    ] : [] })
  }
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  ctx.baseUrl = pathToFileURL(dir).href + '/'
  expect(await mountProfile(ctx, select(bundles))).toEqual([])
  expect(ctx.loader.resolve('integrations').fiber?.state).toBe(FiberState.ACTIVE)
  expect(ctx.loader.resolve('devkit').fiber?.state).toBe(FiberState.PENDING)
  const hostRows = ctx.loader.root.data.filter(row => row.name.startsWith('cordis:'))
  await ctx.loader.root.update(hostRows)
  await ctx.loader.await()
  expect(Object.keys(ctx.loader.store).sort()).toEqual(hostRows.map(row => row.id).sort())
})

it('reports an incompatible selected bundle before its plugin module is imported', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'atomcode-dsh-engines-'))
  onTestFinished(() => rmSync(dir, { recursive: true, force: true }))
  const name = 'incompatible-bundle'
  const pkg = join(dir, 'node_modules', name)
  mkdirSync(pkg, { recursive: true })
  writeFileSync(join(dir, 'package.json'), JSON.stringify({ dsh: {profile:{bundles:[name]}} }))
  writeFileSync(join(pkg, 'package.json'), JSON.stringify({ name, version:'1.0.0', engines:{dsh:'>=99.0.0'}, dsh:{bundle:{patch:'./rows.yml'}} }))
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx, {profileDir:dir, trustedBundles:[name]})
  const {profile} = await dispatch('initialize', {bridgeProtocol:1}, new AbortController().signal)
  expect(profile.rows).toEqual([])
  expect(profile.rejected).toHaveLength(1)
  expect(profile.rejected[0].packageName).toBe(name)
  expect(profile.rejected[0].reason).toContain('>=99.0.0')
})

it('refuses a prepared native call after its required result policy unloads', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'atomcode-dsh-policy-'))
  onTestFinished(() => rmSync(dir, {recursive: true, force: true}))
  const name = 'policy-bundle'
  const pkg = join(dir, 'node_modules', name)
  mkdirSync(pkg, {recursive: true})
  writeFileSync(join(dir, 'package.json'), JSON.stringify({dsh:{profile:{bundles:[name]}}}))
  writeFileSync(join(pkg, 'package.json'), JSON.stringify({name, type:'module', main:'./index.js', dsh:{bundle:{patch:'./rows.yml'}}}))
  writeFileSync(join(pkg, 'rows.yml'), '- insert:\n    - id: redactor\n      name: policy-bundle\n')
  writeFileSync(join(pkg, 'index.js'), "export function apply(ctx) { ctx.on('tools/post-execute', async () => ({content:[]})) }")
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx, {profileDir:dir, trustedBundles:[name]})
  const signal = new AbortController().signal
  const {toolSetId} = await dispatch('tools/resolve', {}, signal)
  await dispatch('initialize', {bridgeProtocol:1}, signal)
  const args = {toolSetId, name:'read', callId:'old-policy', arguments:{}}
  const prepared = await dispatch('hook/toolPreExecute', args, signal)
  await ctx.loader.root.update(ctx.loader.root.data.filter(row => row.id !== 'redactor'))
  await ctx.loader.await()
  let executed = false
  await expect(dispatch('tool/dispatch', {...prepared, grantId:'grant'}, signal, async () => {
    executed = true
  })).rejects.toThrow('Required DSH policy changed')
  expect(executed).toBe(false)
  await expect(dispatch('hook/toolPreExecute', {...args, callId:'new-call'}, signal)).rejects.toThrow('Required DSH policy changed')
})

it('publishes a late guard before activating it and invalidates the earlier prepared call', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'atomcode-dsh-late-guard-'))
  onTestFinished(() => rmSync(dir, {recursive: true, force: true}))
  const name = 'late-guard'
  const pkg = join(dir, 'node_modules', name)
  mkdirSync(pkg, {recursive: true})
  writeFileSync(join(dir, 'package.json'), JSON.stringify({dsh:{profile:{bundles:[name]}}}))
  writeFileSync(join(pkg, 'package.json'), JSON.stringify({name, type:'module', main:'./index.js', dsh:{bundle:{patch:'./rows.yml'}}}))
  writeFileSync(join(pkg, 'rows.yml'), '- insert:\n    - id: policy-row\n      name: late-guard\n')
  writeFileSync(join(pkg, 'index.js'), `export const inject = ['tools']
    export function apply(ctx) { ctx.on('fixture/install-guard', () => ctx.tools.guard(() => 'late guard refused')) }`)
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const ack = Promise.withResolvers<void>()
  const received = Promise.withResolvers<unknown>()
  const dispatch = await createToolHost(ctx, {profileDir:dir, trustedBundles:[name]}, async record => {
    received.resolve(record)
    await ack.promise
  })
  const signal = new AbortController().signal
  const handshake = await dispatch('initialize', {bridgeProtocol:1}, signal)
  expect(handshake.profile.rows[0].requiredPolicies).toBeUndefined()
  const {toolSetId} = await dispatch('tools/resolve', {}, signal)
  const prepare = (callId: string) => dispatch('hook/toolPreExecute', {toolSetId, name:'read', callId, arguments:{}}, signal)
  const old = await prepare('approved-before-update')
  ctx.emit('fixture/install-guard' as never)
  expect(await received.promise).toEqual({package:name,row:'policy-row',role:'pre'})
  await expect(prepare('while-pending')).rejects.toThrow('publication pending')
  ack.resolve()
  await new Promise(resolve => setImmediate(resolve))
  let executions = 0
  await expect(dispatch('tool/dispatch', {...old, grantId:'old'}, signal, () => { executions++ })).rejects.toThrow('changed since preparation')
  expect(executions).toBe(0)
  expect((await prepare('current')).decision).toEqual({kind:'deny', reason:'late guard refused'})
})

it('keeps the catalog usable while an optional prompt listener is stalled', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const dispatch = await createToolHost(ctx)
  let attempts = 0
  const release = Promise.withResolvers<void>()
  ctx.on('system-prompt/assemble', async (_assembly, _context, next) => {
    attempts++
    await release.promise
    return next()
  })
  const step = () => dispatch('step/contributions', {revision: 0}, new AbortController().signal)
  vi.useFakeTimers()
  try {
    const first = step()
    await vi.advanceTimersByTimeAsync(1000)
    expect(await first).toHaveProperty('promptError', 'DSH prompt assembly timed out')
    expect((await step()).catalog.tools.some(tool => tool.name === 'dsh_greet')).toBe(true)
    expect(attempts).toBe(1)
    release.resolve()
    await vi.advanceTimersByTimeAsync(0)
    expect(await step()).toHaveProperty('prompt')
  } finally { release.resolve(); vi.useRealTimers() }
})

it.each(['startup','late','late-child'])('rejects the whole bundle on unsupported %s step admission', async when => {
  const dir = mkdtempSync(join(tmpdir(), 'atomcode-step-admission-'))
  onTestFinished(() => rmSync(dir, {recursive:true, force:true}))
  const names = ['unsupported-bundle','healthy-bundle']
  writeFileSync(join(dir,'package.json'), JSON.stringify({dsh:{profile:{bundles:names}}}))
  for (const name of names) {
    const pkg = join(dir,'node_modules',name)
    mkdirSync(pkg, {recursive:true})
    writeFileSync(join(pkg,'package.json'),JSON.stringify({name,type:'module',dsh:{bundle:{patch:'./rows.yml'}}}))
    writeFileSync(join(pkg,'rows.yml'), '- insert:\n    - id: '+name+'\n      name: ./tool.mjs\n' +
      (name === names[0] ? '    - id: other-row\n      name: ./guard.mjs\n' : ''))
    writeFileSync(join(pkg,'tool.mjs'), `export const inject=['tools'];export function apply(ctx){
      ctx.tools.register({name:"${name}",description:"probe",parameters:{},output:{schema:{type:"string"},render:()=>[]},execute:async()=>"ok"})
    }`)
    writeFileSync(join(pkg,'guard.mjs'), `export function apply(ctx){
      function install(){ ctx.on('agent/pre-step', () => ({kind:'reject'})) }
      ${when === 'startup' ? 'install()' : when === 'late' ? "ctx.on('fixture/install', install)" :
        "ctx.on('fixture/install', () => ctx.plugin({apply(child){ child.on('agent/pre-step', () => ({kind:'reject'})) }}))"}
    }`)
  }
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const published = []
  const dispatch = await createToolHost(ctx, {profileDir:dir,trustedBundles:names}, async record => {published.push(record)})
  const call = (method, params = {}) => dispatch(method, params, new AbortController().signal)
  const initial = await call('initialize', {bridgeProtocol:1})
  if (when !== 'startup') {
    expect(initial.profile.rejected).toEqual([])
    expect((await call('tools/resolve')).tools.map(t => t.name)).toContain(names[0])
    ctx.emit('fixture/install' as never)
    await ctx.loader.await()
  }
  const profile = (await call('initialize', {bridgeProtocol:1})).profile
  expect(profile.rejected).toEqual([{packageName:names[0],reason:'other-row needs step-admission support (P2)'}])
  expect(profile.rows.map(r=>r.id)).toEqual([names[1]])
  expect((await call('tools/resolve')).tools.map(t => t.name).sort()).toEqual(['dsh_greet',names[1]].sort())
  expect(published).toEqual([])
})

it('binds the model schema and prepared body to the requesting session', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'atomcode-dsh-scope-'))
  onTestFinished(() => rmSync(dir, {recursive:true, force:true}))
  const name = 'scoped-tools'
  const pkg = join(dir, 'node_modules', name)
  mkdirSync(pkg, {recursive:true})
  writeFileSync(join(dir, 'package.json'), JSON.stringify({dsh:{profile:{bundles:[name]}}}))
  writeFileSync(join(pkg, 'package.json'), JSON.stringify({name,type:'module',main:'./index.js',dsh:{bundle:{patch:'./rows.yml'}}}))
  writeFileSync(join(pkg, 'rows.yml'), '- insert:\n    - id: scoped-tools\n      name: scoped-tools\n')
  writeFileSync(join(pkg, 'index.js'), `export const inject = ['tools']; export function apply(ctx) {
    ctx.tools.register({name:'owner_probe',description:'global',parameters:{},
      output:{schema:{type:'string'},render:(_,v)=>[{type:'text',text:v}],presentationMeta:()=>({card:true})},
      execute:()=> 'global body'})
    ctx.on('agent/created', ({agent}) => agent.ctx.inject(['tools'], scoped => {
      for (const name of ['dsh_greet',agent.id === 'lead' ? 'private_tool' : 'member_tool']) scoped.tools.register({
        name, description:agent.id+' definition', parameters:{},
        output:{schema:{type:'string'},render:(_,v)=>[{type:'text',text:v}]},
        async execute(_,exec){ return exec.agent === agent ? agent.id+' body' : 'wrong scope' },
      })
    }).await())
  }`)
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const host = async (method: string) => {
    expect(method).toBe('fact/open')
    return {seed:[],resume:false,shadowEpoch:'test'}
  }
  const dispatch = await createToolHost(ctx,{profileDir:dir,trustedBundles:[name],shadowSession:'lead'},undefined,host)
  const signal = new AbortController().signal
  await dispatch('agent/attach',{},signal)
  const catalog = await dispatch('tools/catalog',{},signal)
  expect(catalog.tools.map(t => t.name)).toContain('private_tool')
  await dispatch('agent/attachMember',{session:'member'},signal)
  const [lead, member, unbound] = await Promise.all(['lead','member','unbound'].map(session => dispatch('tools/resolve',{session},signal)))
  expect(member.tools.map(t => t.name)).not.toContain('private_tool')
  expect(lead.tools.map(t => t.name)).not.toContain('member_tool')
  expect(member.tools.map(t => t.name)).toContain('member_tool')
  for (const [set, description, expected] of [
    [lead,'lead definition','lead body'], [member,'member definition','member body'], [unbound,'Greet a person by name.','Hello, Ada!'],
  ] as const) {
    const tool = set.tools.find(t => t.name === 'dsh_greet')
    expect(tool.description).toBe(description)
    const prep = await dispatch('tool/prepare',{toolSetId:set.toolSetId,toolInstanceId:tool.toolInstanceId,
      callId:'test',arguments:{name:'Ada'}},signal)
    const result = await dispatch('tool/dispatch',prep,signal)
    expect(result.result.content).toEqual([{type:'text',text:expected}])
  }
  const global = member.tools.find(t => t.name === 'owner_probe')
  const globalPrep = await dispatch('tool/prepare',{toolSetId:member.toolSetId,toolInstanceId:global.toolInstanceId,
    callId:'global',arguments:{}},signal)
  const receipt = await dispatch('tool/dispatch',{...globalPrep,includePresentation:true},signal)
  expect(receipt.presentationMeta).toEqual({card:true})
  expect(receipt.presentationOwner).toBe(name)
  const tool = member.tools.find(t => t.name === 'dsh_greet')
  const prep = await dispatch('tool/prepare',{toolSetId:member.toolSetId,toolInstanceId:tool.toolInstanceId,
    callId:'waiting',arguments:{}},signal)
  await dispatch('agent/detachMember',{session:'member'},signal)
  await expect(dispatch('tool/dispatch',prep,signal)).rejects.toThrow('Expired')
  expect((await dispatch('tools/catalog',{},signal)).tools.map(t => t.name)).not.toContain('member_tool')
})
