import { ask } from '../lib/ask';
import { canReplacePairing } from '../lib/relayDraft';
import { useEffect, useState } from 'preact/hooks';
import { connectionChoices, relayPairingTarget, forgetRelayPairing, pairedDevice } from '../lib/transport';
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
  const [grace, setGrace] = useState(relayStatus === 'checking');
  useEffect(() => {
    if (!grace) return;
    const timer = window.setTimeout(() => setGrace(false), 3000);
    return () => clearTimeout(timer);
  }, [grace]);
  if (relayStatus === 'checking' || (grace && relayStatus === 'waiting')) {
    return <div class="auth-required" role="status" aria-label={t('auth.recover.checking')}>
      <span class="history-loading-spinner" aria-hidden="true" />
    </div>;
  }
  return (
    <div class="auth-required">
      <div class="auth-required-card">
        {relayStatus === 'missing' && connectionChoices.length > 0 ? <>
          <h1>{t('remote.choose')}</h1>
          {connectionChoices.map(({ device, project }) =>
            <button class="btn-auth-retry" key={device} onClick={() => {
              const query = new URLSearchParams({ device });
              if (new URLSearchParams(location.search).get('sync') === '1') query.set('sync', '1');
              location.replace('/webui/?' + query);
            }}><bdi>{project || 'WebUI'}</bdi> · {device.slice(0, 6)}</button>)}
        </> : relayStatus ? <>
          <h1>{t(relayStatus === 'waiting' ? 'auth.relay.waiting' : 'auth.relay.title')}</h1>
          <p role="status">{t(`auth.relay.${relayStatus}Body` as const)}</p>
          {relayStatus === 'waiting' && !replaceLink
            ? <button type="button" class="btn-auth-retry" onClick={() => setReplaceLink(true)}>
                {t('auth.relay.changed')}
              </button>
            : <form class="relay-pair" onSubmit={async event => {
            event.preventDefault();
            const input = event.currentTarget.querySelector('input')!;
            const target = relayPairingTarget(input.value, location.origin);
            if (!target) { setInvalid(true); return; }
            if (!(await canReplacePairing())) return;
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
        {pairedDevice() && <ForgetDevice />}
        {onRetry && relayStatus !== 'missing' && <button class="btn-auth-retry" onClick={onRetry} disabled={checking}>
          {t(checking ? 'auth.recover.checking' : 'auth.recover.retry')}
        </button>}
      </div>
    </div>
  );
}

export function ForgetDevice() {
  const t = useT();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  return <>
    <button class="btn" disabled={busy} onClick={async () => {
      if (!(await ask({ title: t('remote.forget'), body: t('remote.confirmForget'), confirmLabel: t('remote.forget'), cancelLabel: t('common.cancel') }))) return;
      setBusy(true);
      try { await forgetRelayPairing(); }
      catch { setFailed(true); }
      finally { setBusy(false); }
    }}>{t('remote.forget')}</button>
    {failed && <p role="alert">{t('remote.deviceError')}</p>}
  </>;
}
