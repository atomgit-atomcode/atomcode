// Both the cold seed and live appends pass through this translation. A native
// message keeps its identity across reconnect even if a rewind changes offsets.
export function nativeHistory(sessionId) {
  let model
  function project({seq, at, native: fact, extension}) {
    if (extension) return [extension]
    const {turn, step = fact.round} = fact
    const event = (type, data, surface = false) => ({
      type, time: at, data, ...(surface ? {surfaceOp:'append'} : {}),
    })
    const text = value => value ? [{type:'text', text:value}] : []
    const message = (role, content, source) => ({id:`atomcode:${sessionId}:${seq}`, role, content, source})
    const imageBlocks = () => fact.imageBlocks ?? (fact.imageTypes ?? []).map(mime => ({type:'text',text:`[Image: ${mime}]`}))
    switch (fact.kind) {
      case 'request_header': {
        const reason = model === undefined ? 'initial' : fact.reason === 'series' ? 'series' : model !== fact.model ? 'change' : undefined
        model = fact.model
        return reason ? [event('request/header',{header:{config:{provider:'atomcode',model}},reason})] : []
      }
      case 'turn_start': return [event('turn/start',{turn})]
      case 'step_start': return [event('step/start',{turn,step})]
      case 'step_end': return [event('step/end',{turn,step})]
      case 'injected':
        if (fact.origin?.extension?.namespace === 'dsh') {
          const {id,source} = fact.origin.extension
          return [event('user/message',{id,role:'user',content:[{type:'text',text:fact.text}],source},true)]
        }
        // Ordinary injected context shares the native user-message representation.
      case 'user_message':
        return [event('user/message', message('user', [...text(fact.text), ...imageBlocks()],
          fact.kind === 'injected' ? {kind:'atomcode-injection', origin:fact.origin} : {kind:'user'}), true)]
      case 'assistant_message':
      case 'partial_reply': {
        const calls = fact.tool_calls ?? []
        const content = [...(fact.reasoning ? [{type:'reasoning',text:fact.reasoning}] : []),
          ...text(fact.text), ...calls.map(call => ({type:'tool-call', ...call}))]
        return [event('assistant/message', {turn, step, stream:[],
          message:message('assistant',content,{kind:'model',provider:'atomcode',model:fact.model ?? model ?? 'unknown'}),
          ...(fact.kind === 'partial_reply' ? {interrupted:true} : {})}, true),
          ...calls.map(c => event('tool/call',{turn,step,callId:c.id,name:c.name,arguments:c.arguments}))]
      }
      case 'tool_result_logged': {
        const callId = fact.call_id
        return [event('tool/result',{turn,step,
          ...(!fact.is_error && fact.presentationMeta !== undefined ? {meta:fact.presentationMeta} : {}),
          message:{
          ...message('tool',[...text(fact.content), ...imageBlocks()],{kind:'tool',callId}),
          toolCallId:callId,isError:fact.is_error,
        }},true)]
      }
      case 'interrupted': return [event('atomcode/interrupted',{turn,undone:fact.undone})]
      case 'turn_end': {
        let reason
        if (fact.stop === 'Stopped') reason = {kind:'completed'}
        else if (fact.stop === 'Cancelled') reason = {kind:'aborted',reason:{kind:'legacy'}}
        else if (['PromptRejected','PolicyDenied','StoppedByPolicy','MaxRounds','MaxContinuations','RepeatLoop','ToolLoopDetected','RunawayFuse'].includes(fact.stop)) reason = {kind:'blocked'}
        else reason = {kind:'error',error:{code:fact.stop,message:fact.error ?? fact.stop}}
        return [event('turn/end',{turn,reason})]
      }
      default: throw new Error('Unknown AtomCode history record: ' + fact.kind)
    }
  }
  return project
}
