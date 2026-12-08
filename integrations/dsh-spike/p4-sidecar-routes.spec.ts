import { Context } from '@deepseek-ai/cordis'
import { expect, it, onTestFinished } from 'vitest'
import { installWebRoutes } from './sidecar/web-server.mjs'

it('binds a plugin route to its Cordis caller and removes it with that caller', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const trusted = new Map()
  const dispatch = await installWebRoutes(ctx, fiber => trusted.get(fiber))
  const mount = (name: string) => ctx.plugin({
    name, inject:['webServer'],
    apply(owner: Context) {
      trusted.set(owner.fiber,name)
      owner.webServer.register({kind:'prefix',path:'/api',auth:'anonymous',handler(_,res) {res.end(name)}})
    },
  })
  const a = mount('first'), b = mount('second')
  await Promise.all([a.await(),b.await()])
  const req = () => new Request('https://plugin.invalid/api/show')
  expect(await (await dispatch('first',req())).text()).toBe('first')
  expect(await (await dispatch('second',req())).text()).toBe('second')
  await a.dispose()
  expect((await dispatch('first',req())).status).toBe(404)
  expect(await (await dispatch('second',req())).text()).toBe('second')
})
