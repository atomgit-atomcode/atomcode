import { describe, expect, it } from 'vitest'
import { composeProfile } from './sidecar/profile.mjs'

const host = [{ id: 'root', name: 'group', group: true, config: [{ id: 'tools', name: 'registry' }] }]
const extension = { id: 'extension', name: '@fixture/bundle' }
const insert = { insert: [extension] }

describe('profile admission before importing a plugin', () => {
  it('retains valid layers on both sides of a rejected bundle', () => {
    const { entries, rejected } = composeProfile(host, [
      { packageName: 'first', patches: [insert] },
      { packageName: 'invalid', patches: [{ insert: [{ id: 'partial', name: 'partial' }] }, { id: 'tools', disabled: true }] },
      { packageName: 'last', patches: [{ id: 'extension', config: { enabled: true } }] },
    ])
    expect(entries).toEqual([...host, { ...extension, config: { enabled: true } }])
    expect(rejected).toEqual([{ packageName: 'invalid', reason: 'protected row: tools' }])
  })

  it.each([
    [{ id: 'root', disabled: true }],
    [{ id: 'root', config: [] }],
    [{ insert: [{ id: 'another', name: 'group', group: true, config: [{ id: 'tools', name: 'other' }] }] }],
    [{ insert: [{ id: 'agent-factory', name: 'replacement' }] }],
    [insert, insert],
  ])('rejects protected descendants, future services and ambiguous identities', (...patches) => {
    const result = composeProfile(host, [{ packageName: 'profile', patches }])
    expect(result.rejected).toHaveLength(1)
    expect(result.entries).toEqual(host)
  })
  it('admits approved profile rows and rejects an entire profile patch on a protected or unapproved module', () => {
    const bundle = { packageName: '@fixture/bundle', patches: [insert] }
    const overlay = { packageName: 'cordis.patch.yml', approvedModules: ['@fixture/bundle'], patches: [
      { id: 'extension', config: { count: 2 } },
      { insert: [{id:'second', name:'@fixture/bundle/second'}] },
    ] }
    const denied = composeProfile(host, [
      {...bundle, patches: [{id:'tools', disabled:true}]},
      {...overlay, patches: [overlay.patches[1]]},
    ])
    expect(denied.rejected.map(layer => layer.packageName)).toEqual(['@fixture/bundle', 'cordis.patch.yml'])
    expect(denied.entries).toEqual(host)
    const active = composeProfile(host, [bundle, overlay])
    expect(active.rejected).toEqual([])
    expect(active.owners.get('second')).toBe('@fixture/bundle')
    expect(active.entries.find(e => e.id === 'extension')?.config).toEqual({count:2})
    for (const extra of [{id:'tools', disabled:true}, {insert:[{id:'foreign',name:'other-package'}]}]) {
      const rejected = composeProfile(host, [bundle, {...overlay, patches:[...overlay.patches, extra]}])
      expect(rejected.rejected[0].packageName).toBe('cordis.patch.yml')
      expect(rejected.entries).toEqual([...host, extension])
      expect(rejected.owners.has('second')).toBe(false)
    }
  })

})
