import { Context } from '@deepseek-ai/cordis'
import { installConnection } from '@deepseek-ai/dsh-client-connection/client'
import * as registry from '@deepseek-ai/dsh-typert-registry/client'
import * as gateway from '@deepseek-ai/dsh-api-gateway/client'
import { expect, it, vi } from 'vitest'
import contribution from './commands.remote.mjs'

it('projects the generated command catalog and binds cancellation to a single invocation', async () => {
  const ctx = new Context()
  const started = Promise.withResolvers<void>()
  const execution = { commandId: 'cmd-1', result: { kind: 'success', sourceEventSeq: 7 } }
  const catalog = [{ definitionId: 'fixture.choose', name: 'choose', description: 'Choose an item', input: { hint: 'item', attachments: true } }]
  const call = vi.fn(async (_channel: string, endpoint: string, payload: unknown, signal?: AbortSignal) => {
    if (endpoint === 'commands/list') return { ok: true as const, value: catalog }
    if (endpoint !== 'commands/execute' || !signal) throw new Error('unexpected invocation')
    const { args } = payload as { args: { line: string } }
    if (args.line === '/choose completed') return { ok: true as const, value: execution }
    started.resolve()
    await new Promise<void>((_, reject) => {
      signal.throwIfAborted()
      signal.addEventListener('abort', () => reject(signal.reason), { once: true })
    })
    throw new Error('command unexpectedly completed')
  })
  await ctx.plugin(registry)
  installConnection(ctx, { interactions: 'none', transport: { rpc: { call } } })
  const client = ctx.plugin(gateway)
  await client
  try {
    const unmount = await ctx.remote.$mount(contribution)
    try {
      const commands = ctx.remote.commands
      const controller = new AbortController()
      const attachments = [{ type: 'file' as const, receiptId: 'receipt-1' }]
      const executing = commands.execute('session-a', '/choose item', attachments, controller.signal)
      await started.promise
      expect(call).toHaveBeenCalledWith('/api', 'commands/execute', {
        args: { agentId: 'session-a', line: '/choose item', submittedAttachments: attachments },
      }, expect.any(AbortSignal))
      await expect(commands.list('session-b')).resolves.toEqual({ ok: true, value: catalog })
      expect(call).toHaveBeenCalledWith('/api', 'commands/list', {
        args: { agentId: 'session-b' },
      }, expect.any(AbortSignal))
      await expect(commands.execute('session-b', '/choose completed', [])).resolves.toEqual({
        ok: true, value: execution,
      })
      controller.abort()
      await expect(executing).resolves.toMatchObject({ ok: false, error: { code: 'gateway/cancelled' } })
      await expect(commands.list('session-a')).resolves.toEqual({ ok: true, value: catalog })
    } finally {
      await unmount()
    }
    expect(ctx.get('remote.commands')).toBeUndefined()
  } finally {
    await client.dispose()
  }
})
