// A grant belongs to one package in one host generation. The native host
// selects the session for billing and routing. Plugin sessionId is not a grant.
import {randomUUID} from 'node:crypto'
import Llm, {LlmAdapter,LlmError,offloadedImageText,textOnlyImageText} from '@deepseek-ai/dsh-llm'

async function projectMessages(messages, vision, store, signal) {
  const result = []
  for (const message of messages) {
    const content = []
    for (const block of message.content) {
      if (block.type === 'input-image') throw Error('Expected a DSH attachment reference')
      if (block.type !== 'image') { content.push(block); continue }
      if (block.offloaded || !vision) {
        content.push({type:'text',text:(block.offloaded ? offloadedImageText : textOnlyImageText)(block.attachment)})
        continue
      }
      if (message.role !== 'user') throw Error('Expected user image input')
      if (block.attachment.attachmentId.startsWith('atomcode-image:')) {
        content.push({type:'session-image',id:block.attachment.attachmentId})
        continue
      }
      if (!store) throw Error('Missing DSH attachment store for plugin image')
      signal.throwIfAborted()
      const {ref,data} = await store.readImage(block.attachment,signal)
      content.push({type:'input-image',media_type:ref.mediaType,data:Buffer.from(data).toString('base64')})
    }
    result.push({...message,content})
  }
  return result
}

export function modelService(bind, request) {
  return {
    async apply(ctx) {
      const binding = bind(ctx.fiber.entry?.options.id)
      if (!binding) throw Error('Expected a host-owned model service row')
      const lifetime = new AbortController()
      ctx.effect(() => () => lifetime.abort(new LlmError('Plugin model was retired','ABORTED')))
      const {grant,provider,model} = binding
      let attachments
      ctx.inject(['attachments'],scope => {
        attachments = scope.attachments
        scope.effect(() => () => { attachments = undefined })
      })
      class RuntimeAdapter extends LlmAdapter {
        async listModels() { return [{id:model,name:model}] }
        async resolveModel(selectedProvider,selectedModel) {
          if (selectedProvider !== provider || selectedModel !== model) throw Error('Model selection changed')
          return {provider,id:model,name:model,inputModalities:binding.vision ? ['text','image'] : ['text']}
        }
        async *stream(options) {
          const signal = options.signal ? AbortSignal.any([lifetime.signal,options.signal]) : lifetime.signal
          signal.throwIfAborted()
          const handle = {grant,call:randomUUID()}
          let closing
          const close = () => closing ??= request('llm/close',handle,AbortSignal.timeout(5000)).catch(() => {})
          signal.addEventListener('abort',close,{once:true})
          try {
            const {signal:_signal,sessionId:_session,...generation} = options
            generation.messages = await projectMessages(options.messages,binding.vision,attachments,signal)
            signal.throwIfAborted()
            await request('llm/open',{...handle,generation},signal)
            while (true) {
              const chunk = await request('llm/next',handle,signal)
              signal.throwIfAborted()
              if (chunk.type === 'finish') {
                await close()
                yield chunk
                return
              }
              yield chunk
            }
          } finally {
            signal.removeEventListener('abort',close)
            await close()
          }
        }
      }
      await ctx.plugin(Llm).await()
      ctx.inject(['llm'],scope => { scope.llm.registerAdapter([provider],new RuntimeAdapter()) })
    },
  }
}
