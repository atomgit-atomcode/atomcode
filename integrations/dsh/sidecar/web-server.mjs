import {Service} from '@deepseek-ai/cordis'
import {packageRoutes} from './web-routes.mjs'

// The Cordis caller context determines ownership. Plugins never choose the
// package table they register into. Dispatch is available only to the host.
export async function installWebRoutes(ctx, ownerOf, isHostDefault = () => false) {
  const tables = new Map()
  class WebServer extends Service {
    constructor(owner) { super(owner, 'webServer') }
    register(definition) {
      const pkg = ownerOf(this.ctx.fiber)
      if (!pkg) throw Error('Plugin route has no trusted package owner')
      let routes = tables.get(pkg)
      if (!routes) tables.set(pkg, routes = packageRoutes())
      return this.ctx.effect(() => routes.register(definition, isHostDefault(this.ctx.fiber)), 'webServer.register()')
    }
  }
  await ctx.plugin(WebServer).await()
  ctx.effect(() => () => tables.clear())
  return (pkg, request, peer) => tables.get(pkg)?.dispatch(request, peer) ?? new Response(null,{status:404})
}
