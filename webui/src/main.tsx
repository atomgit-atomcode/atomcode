import { prepareRelayPairing, apiFetch, hasRelayPairing, relayPage, UNAUTHORIZED_EVENT } from './lib/transport';
import { render } from 'preact';
import { App } from './app';
import { SettingsProvider } from './settings';
// Bundled serif for the landing greeting (close to claude.ai's display serif).
import '@fontsource/source-serif-4/400.css';
import '@fontsource/source-serif-4/500.css';
// KaTeX 数学渲染样式（字体经 Vite 打包进 dist，随二进制嵌入）。
import 'katex/dist/katex.min.css';
import './styles/theme.css';
import './styles/app.css';
import './index.css';

import { AuthRequired } from './components/AuthRequired';
import { CompatNotice } from './components/CompatNotice';
import { GatewayNotice } from './components/GatewayNotice';
import { type WebuiAccess, probeWebuiAccess } from './lib/compat';
import { createAccessRecovery } from './lib/accessRecovery';
import { getToken, type ProjectState } from './api';

import { useEffect, useRef, useState } from 'preact/hooks';

/**
 * The app, or — when the daemon does not know this page — where to get the
 * link that it does know.
 *
 * Asked once before the app mounts (opened without the link the terminal
 * printed) and again whenever the app hears a 401 (the webui restarted under
 * an open page). Revalidate on a protected endpoint and retry without
 * unmounting an already-open App: one failed relay request is not permanent
 * evidence of a missing link.
 */
function Root({ initial }: { initial: WebuiAccess | 'checking' }) {
  // Initial project/session loads only run on mount. Wait out a relay outage
  // before starting them, but keep an already running app and its draft.
  const initially = initial === 'allowed' || (!relayPage && initial === 'unavailable');
  const [access, setAccess] = useState(initial);
  const project = useRef<ProjectState>();
  const [ok, setOk] = useState(initially);
  const [mounted, setMounted] = useState(initially);
  const [checking, setChecking] = useState(false);
  const recoveryRef = useRef<ReturnType<typeof createAccessRecovery> | null>(null);
  useEffect(() => {
    if (relayPage && !hasRelayPairing()) return;
    const recovery = createAccessRecovery({
      probe: () => probeWebuiAccess(apiFetch, getToken(), relayPage ? 6000 : 3000,
        relayPage && !project.current ? value => {
          if (value && typeof value === 'object' && 'working_dir' in value && typeof value.working_dir === 'string'
              && 'project_hash' in value && typeof value.project_hash === 'string') {
            project.current = value as ProjectState;
          }
        } : undefined),
      onChecking: setChecking,
      onResult: (result) => {
        setAccess(result);
        if (result === 'allowed') { setMounted(true); setOk(true); }
        else if (result === 'denied') setOk(false);
        // An offline relay is not evidence that the browser lost authorization.
      },
    });
    recoveryRef.current = recovery;
    const check = () => { void recovery.check(); };
    const visible = () => { if (document.visibilityState === 'visible') check(); };
    window.addEventListener(UNAUTHORIZED_EVENT, check);
    window.addEventListener('online', check);
    window.addEventListener('pageshow', check);
    document.addEventListener('visibilitychange', visible);
    if (!initially) check();
    return () => {
      recovery.dispose();
      recoveryRef.current = null;
      window.removeEventListener(UNAUTHORIZED_EVENT, check);
      window.removeEventListener('online', check);
      window.removeEventListener('pageshow', check);
      document.removeEventListener('visibilitychange', visible);
    };
  }, []);
  return <>
    {/* Preserve drafts, subscriptions and scroll intent during access recovery.
        Protected requests still require the existing server-side credentials. */}
    {mounted && <div style={{ display: 'contents', visibility: ok ? 'visible' : 'hidden' }} aria-hidden={!ok}><App initialProject={project.current} /></div>}
    {!ok && <div class="auth-required-overlay"><AuthRequired
      recovering={mounted}
      relayStatus={relayPage ? (!hasRelayPairing() ? 'missing' : access === 'checking' ? 'checking' : access === 'unavailable' ? 'waiting' : 'denied') : undefined}
      checking={checking}
      onRetry={() => { void recoveryRef.current?.check(); }}
    /></div>}
  </>;
}

// The installed app's answer for when the webui is not running (`public/sw.js`):
// a page that says how to start it, instead of the browser's "can't reach this
// page". Only where the browser allows a worker — localhost is a secure
// context; a plain-http LAN address is not, and simply goes without.
if ('serviceWorker' in navigator && window.isSecureContext) {
  navigator.serviceWorker.register('./sw.js', { scope: './' }).catch(() => {
    /* no offline page; everything else works as before */
  });
}

/**
 * The bars across the top, and the space they take.
 *
 * They are `position: fixed` so they survive every page state, which also means
 * the app shell below does not know they are there: without this the stack covers
 * the floating menu button and nobody can reach the session list while a banner is
 * showing. The measured height goes into `--notice-height`, which `.app` reserves
 * in its own padding — the safe-area part is subtracted first, because `.app`
 * already reserves that.
 */
function NoticeStack() {
  const ref = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const apply = () => {
      const safeArea = Number.parseFloat(getComputedStyle(el).paddingTop) || 0;
      const height = Math.max(0, el.getBoundingClientRect().height - safeArea);
      document.documentElement.style.setProperty('--notice-height', `${height}px`);
    };
    apply();
    const observer = new ResizeObserver(apply);
    observer.observe(el);
    return () => {
      observer.disconnect();
      document.documentElement.style.setProperty('--notice-height', '0px');
    };
  }, []);
  return (
    <div class="notice-stack" ref={ref}>
      {/* Both can be true at once (an old WebView *and* an unsigned build); they
          stack in flow so neither draws on top of the other. */}
      <CompatNotice />
      <GatewayNotice />
    </div>
  );
}

// Start the longer relay probe once, inside Root. Don't leave a blank page
// while a sleeping host or a slow network is being checked.
if (relayPage) {
  render(<div class="auth-required" role="status"><span class="history-loading-spinner" /></div>,
    document.getElementById('app')!);
}
const bootstrap = relayPage
  ? prepareRelayPairing().then<WebuiAccess | 'checking'>(() => hasRelayPairing() ? 'checking' : 'denied')
  : probeWebuiAccess(apiFetch, getToken());
void bootstrap.then((initial) => {
  render(
    <SettingsProvider>
      <NoticeStack />
      <Root initial={initial} />
    </SettingsProvider>,
    document.getElementById('app')!,
  );
});
