import { useEffect, useState } from 'preact/hooks';
import { closeInterruptedSession, listInterruptedSessions, type InterruptedSession } from '../api';
import { useT } from '../settings';
import { showToast } from '../lib/toast';
import { Notice } from './Notice';

/**
 * What the last run of AtomCode was cut off in, asked about once per page load.
 *
 * Going on runs commands and costs tokens, so it is the person's to say. Closing
 * the notice decides nothing: the same tasks are offered the next time.
 */
export function InterruptedSessions({ onContinue }: { onContinue: (session: InterruptedSession) => void }) {
  const t = useT();
  const [sessions, setSessions] = useState<InterruptedSession[]>([]);
  const [closing, setClosing] = useState<string | null>(null);
  useEffect(() => {
    let gone = false;
    // An offer, not a feature the page needs: a service without it says nothing.
    listInterruptedSessions().then(list => { if (!gone) setSessions(list); }, () => {});
    return () => { gone = true; };
  }, []);
  if (!sessions.length) return null;
  const drop = (id: string) => setSessions(list => list.filter(session => session.id !== id));
  async function close(session: InterruptedSession) {
    setClosing(session.id);
    try {
      await closeInterruptedSession(session.project_hash, session.id);
      drop(session.id);
    } catch (error) {
      showToast(t('interrupted.closeFailed', { error: error instanceof Error ? error.message : String(error) }), 'error');
    } finally {
      setClosing(null);
    }
  }
  return (
    <Notice class="session-fork-notice interrupted-sessions" dismissLabel={t('interrupted.later')} onDismiss={() => setSessions([])}>
      {t('interrupted.title', { n: sessions.length })}
      <ul>
        {sessions.map(session => {
          const name = session.name || t('mention.unnamedSession');
          return <li key={session.id}>
            <span class="interrupted-name" title={session.working_dir}>{name}</span>
            <span class="notice-actions">
              <button type="button" aria-label={t('interrupted.continueNamed', { name })}
                onClick={() => { drop(session.id); onContinue(session); }}>{t('interrupted.continue')}</button>
              <button type="button" aria-label={t('interrupted.closeNamed', { name })} disabled={closing !== null}
                onClick={() => void close(session)}>{t('interrupted.close')}</button>
            </span>
          </li>;
        })}
      </ul>
    </Notice>
  );
}
