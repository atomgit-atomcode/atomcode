import Approval from '@deepseek-ai/dsh-user-approval'

export async function installApproval(local, ownerOf, requestHost) {
  class HostApproval extends Approval {
    constructor(ctx, config) {
      // The upstream service owns policy, turn validation and the audit pair.
      // Keep its interactive decision at the host even if a plugin prepends an answerer.
      super(ctx.extend({
        async waterfall(subject, event, ...args) {
          if (event !== 'approval/request') return ctx.waterfall(subject, event, ...args)
          const [req] = args
          const owner = ownerOf(req.agent)
          if (!owner) return 'unavailable'
          const signal = req.signal ? AbortSignal.any([owner.signal, req.signal]) : owner.signal
          const outcome = await requestHost('approval/request', {session:owner.session, shadowEpoch:owner.epoch,
            tool:req.toolName, callId:req.callId, reason:req.reason}, signal)
          return signal.aborted ? 'cancelled' : outcome
        },
      }), config)
      // Cordis normally rebinds service methods to the consumer's context.
      this.request = this.request.bind(this)
    }
  }
  await local.plugin(HostApproval, {policy:'ask'}).await()
}
