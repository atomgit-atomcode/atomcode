// Run the locked controller's destination matrix in the same release gate.
// A removed or relocated upstream suite must be reviewed during an upgrade.
import '../../packages/client/ui-sidebar-right/tests/open-destination.client.spec.ts'
import { expect, it } from 'vitest'
import { controllerHarness } from '../../packages/client/ui-sidebar-right/tests/controller-harness.client.ts'

it('a synchronous split immediately accepts a targeted open and rejects a competing split', () => {
  const h = controllerHarness()
  h.publish()
  h.controller.openResource('dsh-resource://file/session/s-test/original.txt')
  const left = h.layout().activePaneId
  const original = h.tabOf('original.txt')
  h.room.allowed = false
  expect(h.controller.split(left)).toBeUndefined()
  h.room.allowed = true
  const right = h.controller.split(left)
  expect(typeof right).toBe('string')
  expect(right).not.toEqual(left)
  expect(h.layout().activePaneId).toBe(right)
  const seed = h.controller.active()
  expect(seed?.kind).toBe('guide')
  if (!right || !seed) throw Error('expected a newly seeded pane')
  h.controller.openResource('dsh-resource://file/session/s-test/second.txt', { paneId: right, replaceTab: seed.id })
  expect(h.layout().activePaneId).toBe(right)
  expect(h.controller.active()?.id).toBe(h.tabOf('second.txt'))
  expect(h.tabOf('original.txt')).toBe(original)
  expect(h.layout().tabs[seed.id]).toBeUndefined()
  const count = h.entries()
  expect(h.controller.split(left)).toBeUndefined()
  expect(h.controller.split(right)).toBeUndefined()
  expect(h.entries()).toBe(count)
})
