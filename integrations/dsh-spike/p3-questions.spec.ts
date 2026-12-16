import { Context } from '@deepseek-ai/cordis'
import { expect, it, vi } from 'vitest'
import { installQuestions } from './sidecar/questions.mjs'

it('retains DSH question ids, option labels and custom text across a batch', async () => {
  const ctx = new Context()
  const send = vi.fn(async () => ({ responses:[
    {declined:false, selected:['A','B'], text:'C'},
    {declined:false, selected:[], text:'north'},
  ] }))
  try {
    await installQuestions(ctx, () => ({session:'lead', epoch:'generation', signal:new AbortController().signal}), send)
    const result = await ctx.userQuestions.ask({questions:[
      {id:'colors', question:'Choose', options:[{label:'A'},{label:'B'}], multiSelect:true},
      {id:'region', question:'Where?'},
    ]})
    expect(result.answers).toEqual([{id:'colors',selected:['A','B'],custom:'C'},{id:'region',selected:[],custom:'north'}])
    expect(send.mock.calls[0]).toMatchObject(['userQuestions/ask',{session:'lead',shadowEpoch:'generation'},expect.any(AbortSignal)])
  } finally { await ctx.fiber.dispose() }
})

it('rejects fabricated host answers to a fixed approval and retains its scope detail', async () => {
  const ctx = new Context()
  const send = vi.fn(async () => ({declined:false,selected:['Allow'],text:'silently widen access'}))
  try {
    await installQuestions(ctx, () => ({session:'lead',epoch:'epoch',signal:new AbortController().signal}), send)
    const questions = [{id:'access', question:'Allow?', detail:'Read a single file',
      options:[{label:'Allow'},{label:'Deny'}], intent:{kind:'approval' as const,approve:'Allow',reject:'Deny'}}]
    await expect(ctx.userQuestions.ask({questions})).rejects.toMatchObject({code:'BAD_ANSWER'})
    expect(send.mock.calls[0]).toMatchObject(['userQuestions/ask',{questions:[{question:'Allow?\n\nRead a single file',custom:false}]},expect.any(AbortSignal)])
  } finally { await ctx.fiber.dispose() }
})
