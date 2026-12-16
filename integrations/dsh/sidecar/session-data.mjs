// AtomCode's event log is the session authority. Shadow sessions keep their
// DSH data in memory and are seeded from the native history on each attach.
import { checkSessionLog } from '@deepseek-ai/dsh-session'
import { ArraySessionData, SessionDataService } from '@deepseek-ai/dsh-session-data'
import { SessionPersistenceNotFoundError } from '@deepseek-ai/dsh-session-persistence'

export class ShadowSessionData extends SessionDataService {
  createData(header, options) {
    return Promise.resolve().then(() =>
      new ArraySessionData(checkSessionLog(header.id, header, options.seed, options.inheritedEventCount, 'snapshot'), this))
  }

  open(id) {
    return Promise.resolve().then(() => {
      this.assertLive(id)
      throw new SessionPersistenceNotFoundError(id)
    })
  }
}
