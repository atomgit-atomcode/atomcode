// The upstream service owns validation, scoped dispatch and its session projection.
import UserQuestions, {UserQuestionError} from '@deepseek-ai/dsh-user-questions'

export async function installQuestions(ctx, ownerOf, requestHost) {
  await ctx.plugin(UserQuestions).await()
  ctx.on('user-questions/request', async (request, next) => {
    const owner = ownerOf(request.agent)
    if (!owner || request.wait?.timed) return next()
    const {questions} = request
    if (questions.length > 4 || new Set(questions.map(q => q.id)).size !== questions.length) {
      throw new UserQuestionError('The host accepts up to four uniquely identified questions', 'BAD_QUESTIONS')
    }
    const signal = request.signal ? AbortSignal.any([owner.signal, request.signal]) : owner.signal
    const items = questions.map(q => ({
      question:q.detail ? q.question + '\n\n' + q.detail : q.question,
      header:q.header || q.question, options:q.options ?? [],
      mode:q.options?.length ? (q.multiSelect ? 'multiple' : 'single') : 'text',
      custom:q.intent?.kind !== 'approval',
    }))
    const reply = await requestHost('userQuestions/ask', {session:owner.session, shadowEpoch:owner.epoch,
      questions:items}, signal)
    if (reply == null) throw new UserQuestionError('No host answer was available', 'NO_PROVIDER')
    const answers = items.length === 1 ? [reply] : reply.responses
    if (!Array.isArray(answers) || answers.length !== items.length) throw new UserQuestionError('Incomplete host answer', 'BAD_ANSWER')
    return {answers:answers.map((answer, i) => {
      if (answer?.declined === true) throw new UserQuestionError('The user dismissed the question', 'ASK_CANCELLED')
      const {selected, text} = answer ?? {}
      const item = items[i]
      if (answer?.declined !== false || !Array.isArray(selected) ||
          selected.some(label => !item.options.some(o => o.label === label)) ||
          new Set(selected).size !== selected.length || (item.mode !== 'multiple' && selected.length > 1) ||
          (text != null && typeof text !== 'string') || (!selected.length && !text?.trim()) ||
          (!item.custom && (text || selected.length !== 1))) {
        throw new UserQuestionError('Invalid host answer', 'BAD_ANSWER')
      }
      return {id:questions[i].id, selected, ...(text ? {custom:text} : {})}
    })}
  })
}
