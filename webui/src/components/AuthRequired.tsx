import { canReplacePairing } from '../lib/relayDraft';
import { useState } from 'preact/hooks';
import { relayPairingTarget } from '../lib/transport';
import { useT } from '../settings';

/**
 * What this page says when it was opened without the link the terminal
 * printed — in a second browser, from a bookmark, after the cookie was
 * cleared. Every request would be refused, and an empty app with nothing
 * loading reads as the service being down.
 *
 * The link is not single-use: the one `/webui` printed works in any browser
 * for as long as that webui runs, so that is where this points.
 */
export function AuthRequired({ recovering = false, checking = false, relayStatus, onRetry }: {
  relayStatus?: 'checking' | 'missing' | 'denied' | 'waiting';
  recovering?: boolean; checking?: boolean; onRetry?: () => void;
} = {}) {
  const t = useT();
  const [replaceLink, setReplaceLink] = useState(false);
  const [invalid, setInvalid] = useState(false);
  if (relayStatus === 'checking') {
    return <div class="auth-required" role="status">{t('auth.recover.checking')}</div>;
  }
  return (
    <div class="auth-required">
      <div class="auth-required-card">
        {relayStatus ? <>
          <h1>{t(relayStatus === 'waiting' ? 'auth.relay.waiting' : 'auth.relay.title')}</h1>
          <p role="status">{t(`auth.relay.${relayStatus}Body` as const)}</p>
          {relayStatus === 'waiting' && !replaceLink
            ? <button type="button" class="btn-auth-retry" onClick={() => setReplaceLink(true)}>
                {t('auth.relay.changed')}
              </button>
            : <form class="relay-pair" onSubmit={event => {
            event.preventDefault();
            const input = event.currentTarget.querySelector('input')!;
            const target = relayPairingTarget(input.value, location.origin);
            if (!target) { setInvalid(true); return; }
            if (!canReplacePairing()) return;
            input.value = '';
            history.replaceState(null, '', target);
            location.reload();
          }}>
            <input type="password" autoComplete="off" required aria-label={t('auth.relay.link')}
              placeholder={t('auth.relay.link')} onInput={() => setInvalid(false)} />
            {invalid && <p role="alert">{t('auth.relay.invalid')}</p>}
            <button class="btn-auth-retry" type="submit">{t('auth.relay.pair')}</button>
          </form>}
        </> : <>
        <h1>{t(recovering ? 'auth.recover.title' : 'auth.required.title')}</h1>
        <p>{t(recovering ? 'auth.recover.body' : 'auth.required.body')}</p>
        <p class="auth-required-hint">{t('auth.required.hint')}</p>
        </>}
        {onRetry && relayStatus !== 'missing' && <button class="btn-auth-retry" onClick={onRetry} disabled={checking}>
          {t(checking ? 'auth.recover.checking' : 'auth.recover.retry')}
        </button>}
      </div>
    </div>
  );
}
