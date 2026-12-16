import { Context } from '@deepseek-ai/cordis'
import Loader from "@deepseek-ai/cordis-plugin-loader"
import * as Connection from '@deepseek-ai/dsh-client-connection'
import { expect, it, onTestFinished } from 'vitest'
import { installWebRoutes } from './sidecar/web-server.mjs'

it('dispatches the original connection Fetch registry inside each package route table', async () => {
  const root = new Context()
  onTestFinished(() => root.fiber.dispose())
  async function mount(name: string) {
    const ctx = root.isolate('webServer').isolate('connection').isolate('connection.authentication')
    const dispatch = await installWebRoutes(ctx, () => name)
    await ctx.plugin(Connection).await()
    const plugin = ctx.plugin({
      name, inject: ['connection'],
      apply(owner: Context) {
        owner.connection.fetch.register({
          path: '/api/label', methods: ['GET'], requestBody: 'buffered',
          async fetch() { return new Response(name) },
        })
      },
    })
    await plugin.await()
    const request = () => new Request('http://localhost/api/label')
    const peer = new Connection.Peer(ctx, {principal: {kind:'owner'}})
    return { read: () => dispatch(name, request(), peer), anonymous: () => dispatch(name, request()), plugin }
  }
  const first = await mount('first')
  const second = await mount('second')
  expect((await first.anonymous()).status).toBe(401)
  expect(await (await first.read()).text()).toBe('first')
  expect(await (await second.read()).text()).toBe('second')
  await first.plugin.dispose()
  expect((await first.read()).status).toBe(404)
  expect(await (await second.read()).text()).toBe('second')
})

it('keeps two Loader bundles with the same connection route independent across an unload', async () => {
  const root = new Context()
  onTestFinished(() => root.fiber.dispose())
  const packages = ['alpha', 'beta']
  const owners = new Map(packages.flatMap(pkg => [
    [pkg, pkg] as const, [pkg + '-connection', pkg] as const,
  ]))
  const dispatch = await installWebRoutes(root, fiber => owners.get(fiber.entry?.options.id))
  await root.plugin(Loader).await()
  root.loader.builtins.connection = Connection
  for (const pkg of packages) {
    root.loader.builtins[pkg] = {
      inject:['connection'],
      apply(owner: Context) {
        owner.connection.fetch.register({
          path:'/api/same', methods:['GET'], requestBody:'buffered',
          async fetch() { return new Response(pkg) },
        })
      },
    }
  }
  const rows = packages.flatMap(pkg => {
    const isolate = {connection:pkg, 'connection.authentication':pkg}
    return [
      {id:pkg + '-connection',name:'cordis:connection',isolate},
      {id:pkg,name:'cordis:' + pkg,isolate},
    ]
  })
  await root.loader.root.update(rows)
  await root.loader.await()
  const peer = new Connection.Peer(root, {principal:{kind:'owner'}})
  const read = (pkg: string) => dispatch(pkg,new Request('http://localhost/api/same'),peer)
  for (const pkg of packages) expect(await (await read(pkg)).text()).toBe(pkg)
  await root.loader.root.update(rows.filter(row => owners.get(row.id) === 'beta'))
  await root.loader.await()
  expect((await read('alpha')).status).toBe(404)
  expect(await (await read('beta')).text()).toBe('beta')
})
