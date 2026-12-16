import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import LocalAttachmentStore from '@deepseek-ai/dsh-attachment-local'
import { Context } from '@deepseek-ai/cordis'
import { createUserMessage } from '@deepseek-ai/dsh-llm'
import { expect, it, onTestFinished } from 'vitest'
import { modelService } from './sidecar/model.mjs'

const options = {
  provider:'fixture',model:'fixture',
  messages:[createUserMessage({source:{kind:'user'},content:[{type:'text',text:'local fixture'}]})],
}

it('closes only the aborted stream while its sibling continues pulling', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const held = Promise.withResolvers<void>()
  const opens: string[] = [], closes: string[] = []
  const row = ctx.plugin(modelService(() => ({provider:'fixture',model:'fixture',grant:'test-bound'}),
    async (method, {call,grant}, signal) => {
      expect(grant).toBe('test-bound')
      if (method === 'llm/open') { opens.push(call); return null }
      if (method === 'llm/close') { closes.push(call); return null }
      expect(method).toBe('llm/next')
      if (opens[0] === call) {
        held.resolve()
        return new Promise((_,reject) => signal.addEventListener('abort',() => reject(signal.reason),{once:true}))
      }
      return {type:'finish',reason:{kind:'stop'}}
    }))
  await row.await()
  const cancel = new AbortController()
  const a = ctx.llm.stream({...options,signal:cancel.signal})[Symbol.asyncIterator]()
  const pending = a.next()
  await held.promise
  const b = ctx.llm.stream(options)[Symbol.asyncIterator]()
  const success = await b.next()
  expect(success.value).toMatchObject({type:'finish',reason:{kind:'stop'}})
  await b.return!()
  cancel.abort()
  expect((await pending).value).toMatchObject({type:'finish',reason:{kind:'aborted'}})
  await a.return!()
  expect(new Set(opens).size).toBe(2)
  expect(closes.sort()).toEqual([...opens].sort())
})

it('rejects a mismatched model before opening a native stream', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  let calls = 0
  await ctx.plugin(modelService(() => ({provider:'fixture',model:'fixture',grant:'bound'}),
    async () => { calls++; throw Error('unexpected native invocation') })).await()
  const result = []
  for await (const chunk of ctx.llm.stream({...options,model:'other'})) result.push(chunk)
  expect(result.at(-1)).toMatchObject({type:'finish',reason:{kind:'error'}})
  expect(calls).toBe(0)
})

it('disposing a model row releases a stream even while the consumer is idle', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const calls: string[] = []
  let active = false
  const row = ctx.plugin(modelService(() => ({provider:'fixture',model:'fixture',grant:'bound'}),
    async (method: string) => {
      calls.push(method)
      if (method === 'llm/open') active = true
      if (method === 'llm/close') active = false
      return {type:'block-start',index:0,blockType:'text'}
    }))
  await row.await()
  const stream = ctx.llm.stream(options)[Symbol.asyncIterator]()
  expect((await stream.next()).value?.type).toBe('block-start')
  expect(active).toBe(true)
  await row.dispose()
  expect(active).toBe(false)
  await stream.return!()
  expect(calls).toEqual(['llm/open','llm/next','llm/close'])
})

it('discards a late chunk after replacing the model and routes new calls to the replacement', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const entered = Promise.withResolvers<void>()
  const delayed = Promise.withResolvers<unknown>()
  const closed: string[] = []
  async function mount(model: string) {
    const grant = 'grant-for-' + model
    const row = ctx.plugin(modelService(() => ({provider:'fixture',model,grant}),
      async (method, frame) => {
        expect(frame.grant).toBe(grant)
        if (method === 'llm/open') {
          expect(frame.generation.model).toBe(model)
          return null
        }
        if (method === 'llm/close') { closed.push(grant); return null }
        if (model === 'original') { entered.resolve(); return delayed.promise }
        return {type:'finish',reason:{kind:'stop'}}
      }))
    await row.await()
    return row
  }
  const original = await mount('original')
  const oldStream = ctx.llm.stream({...options,model:'original'})[Symbol.asyncIterator]()
  const late = oldStream.next()
  await entered.promise
  await original.dispose()
  await mount('replacement')
  const fresh = []
  for await (const chunk of ctx.llm.stream({...options,model:'replacement'})) fresh.push(chunk)
  expect(fresh).toEqual([{type:'finish',reason:{kind:'stop'}}])
  delayed.resolve({type:'text-delta',index:0,text:'from retired model'})
  expect((await late).value).toMatchObject({type:'finish',reason:{kind:'aborted'}})
  await oldStream.return!()
  expect(closed).toEqual(['grant-for-original','grant-for-replacement'])
})

it.each([false,true])('projects stored user images for the selected model (vision=%s)', async vision => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const home = await mkdtemp(join(tmpdir(),'model-image-'))
  onTestFinished(() => rm(home,{recursive:true,force:true}))
  await ctx.plugin(LocalAttachmentStore,{dshHome:home}).await()
  const ref = await ctx.attachments.saveImage({mediaType:'image/png',data:Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC','base64')})
  const expected = await ctx.attachments.readImage(ref)
  let content
  await ctx.plugin(modelService(() => ({provider:'fixture',model:'fixture',grant:'bound',vision}),
    async (method, frame) => {
      if (method === 'llm/open') content = frame.generation.messages[0].content
      return {type:'finish',reason:{kind:'stop'}}
    })).await()
  const chunks = []
  for await (const chunk of ctx.llm.stream({...options,messages:[{role:'user',content:[{type:'image',attachment:ref}]}] } as any)) chunks.push(chunk)
  expect(chunks.at(-1), JSON.stringify(chunks.at(-1))).toMatchObject({type:'finish',reason:{kind:'stop'}})
  expect(content).toEqual([vision ? {type:'input-image',media_type:expected.ref.mediaType,data:Buffer.from(expected.data).toString('base64')} : {type:'text',text:expect.any(String)}])
})

it('fails before opening a native vision stream when attachment storage is absent', async () => {
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  let opened = false
  await ctx.plugin(modelService(() => ({provider:'fixture',model:'fixture',grant:'bound',vision:true}),
    async method => { if (method === 'llm/open') opened = true })).await()
  const attachment = {attachmentId:'missing',mediaType:'image/png',width:1,height:1,bytes:1}
  const chunks = []
  for await (const chunk of ctx.llm.stream({...options,messages:[{role:'user',content:[{type:'image',attachment}]}]} as any)) chunks.push(chunk)
  expect(chunks.at(-1)).toMatchObject({type:'finish',reason:{kind:'error',failure:{message:expect.stringContaining('attachment store')}}})
  expect(opened).toBe(false)
})

it('forwards a projected native history image by reference to the bound host', async () => {
  const {nativeHistory} = await import('./sidecar/history.mjs')
  const ctx = new Context()
  onTestFinished(() => ctx.fiber.dispose())
  const attachmentId = 'atomcode-image:2:0:hash'
  const [event] = nativeHistory('lead')({seq:2,at:0,native:{kind:'user_message',text:'picture',imageBlocks:[
    {type:'image',attachment:{attachmentId,width:1,height:1,bytes:69,mediaType:'image/png'}}]}})
  let content
  await ctx.plugin(modelService(() => ({provider:'fixture',model:'fixture',grant:'bound',vision:true}),
    async (method, frame) => {
      if (method === 'llm/open') content = frame.generation.messages[0].content
      return {type:'finish',reason:{kind:'stop'}}
    })).await()
  for await (const _ of ctx.llm.stream({...options,messages:[event.data]})) {}
  expect(content).toEqual([{type:'text',text:'picture'},{type:'session-image',id:attachmentId}])
})
