import Llm, {LlmAdapter} from '@deepseek-ai/dsh-llm'
class Local extends LlmAdapter {
  async *stream() {
    const text = 'Local model fixture reply'
    yield {type:'block-start',index:0,blockType:'text'}
    yield {type:'text-delta',index:0,text}
    yield {type:'block-end',index:0,block:{type:'text',text}}
    yield {type:'finish',reason:{kind:'stop'}}
  }
}
export async function apply(ctx) {
  await ctx.plugin(Llm).await()
  ctx.inject(['llm'],scope => { scope.llm.registerAdapter(['fixture'],new Local()) })
}
