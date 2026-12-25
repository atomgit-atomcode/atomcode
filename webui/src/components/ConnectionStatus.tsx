import { useEffect, useState } from 'preact/hooks';
import { useT } from '../settings';

// Keep the clock local to the toolbar. Repeated attempts in the same outage
// must not reset the grace period or hide manual retry.
export function ConnectionStatus({ missing, retry }: {
  missing: boolean;
  retry?: () => void;
}) {
  const t = useT();
  const [phase, setPhase] = useState<'silent' | 'waiting' | 'retry'>('silent');
  useEffect(() => {
    const show = window.setTimeout(() => setPhase('waiting'), 3000);
    const offer = window.setTimeout(() => setPhase('retry'), 12000);
    return () => {
      clearTimeout(show);
      clearTimeout(offer);
    };
  }, []);
  if (phase === 'silent') return null;
  if (phase === 'retry' && retry) {
    return <button type="button" class="connection-status"
      onPointerDown={event => event.preventDefault()} onClick={retry}>
      {t(missing ? 'sync.retrySession' : 'sync.retryConnection')}
    </button>;
  }
  return <span class="connection-status" role="status">
    {t(missing ? 'sync.sessionMissing' : retry ? 'sync.relayWaiting' : 'auth.recover.checking')}
  </span>;
}
