import { useEffect, useRef, useState } from 'preact/hooks';
import { ApiCallError, getMcpSession, getMcpStatus, postLiveMcpTrust, setMcpSession, type McpStatusInfo } from './api';
import { useT } from './settings';

const CONNECTING_POLL_MS = 1500;
/** ~30s: a server that never settles must not be polled forever. */
const CONNECTING_POLL_LIMIT = 20;

const message = (error: unknown) => error instanceof Error ? error.message : String(error);

/** The one owner of MCP state in the page: the sidebar shows its count, the MCP
 *  page shows and changes the rest. `open` re-reads it, because servers connect
 *  after the first answer. */
export function useMcp(sessionId: string | null, open: boolean) {
  const t = useT();
  const [status, setStatus] = useState<McpStatusInfo | null>(null);
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const reading = useRef(false);
  const queued = useRef(false);
  const polls = useRef(0);

  const [session, setSession] = useState<{ session: string; paused: boolean } | null>(null);
  const [switching, setSwitching] = useState(false);
  const [switchError, setSwitchError] = useState('');
  const revision = useRef(0);
  const currentSession = useRef(sessionId);
  currentSession.current = sessionId;

  const [trusting, setTrusting] = useState(false);
  const [trustNotice, setTrustNotice] = useState<{ tone: 'warning' | 'error'; text: string } | null>(null);

  function read() {
    if (reading.current) { queued.current = true; return; }
    reading.current = true;
    setLoading(true);
    getMcpStatus()
      .then(next => { setStatus(next); setFailed(false); })
      // What was known stays on screen; the failure is said beside it.
      .catch(() => setFailed(true))
      .finally(() => {
        reading.current = false;
        if (queued.current) {
          queued.current = false;
          read();
        } else {
          setLoading(false);
        }
      });
  }
  function refresh() {
    polls.current = 0;
    read();
  }

  useEffect(refresh, [open, sessionId]);
  useEffect(() => {
    if (!(status?.servers ?? []).some(server => server.status === 'connecting')) {
      polls.current = 0;
      return;
    }
    if (polls.current >= CONNECTING_POLL_LIMIT) return;
    const timer = window.setTimeout(() => { polls.current += 1; read(); }, CONNECTING_POLL_MS);
    return () => window.clearTimeout(timer);
  }, [status]);

  useEffect(() => {
    let cancelled = false;
    const mine = ++revision.current;
    setSession(null);
    setSwitchError('');
    setTrustNotice(null);
    if (sessionId) getMcpSession(sessionId).then(({ paused }) => {
      if (!cancelled && mine === revision.current) setSession({ session: sessionId, paused });
    }).catch(() => {});
    return () => { cancelled = true; };
  }, [sessionId, open]);

  async function toggleSession() {
    const target = session;
    if (!target || target.session !== sessionId || switching) return;
    const mine = ++revision.current;
    const shown = () => currentSession.current === target.session;
    setSwitching(true);
    setSwitchError('');
    try {
      const { paused } = await setMcpSession(target.session, !target.paused);
      if (shown() && mine === revision.current) {
        setSession({ session: target.session, paused });
        refresh();
      }
    } catch (error) {
      if (shown() && mine === revision.current) setSwitchError(message(error));
    } finally {
      setSwitching(false);
      // Coming back to this session may have read its state before this change
      // committed. Ask again rather than applying a now-stale answer.
      if (shown() && mine !== revision.current) {
        const again = ++revision.current;
        void getMcpSession(target.session).then(({ paused }) => {
          if (shown() && again === revision.current) setSession({ session: target.session, paused });
        }).catch(() => {});
      }
    }
  }

  async function trust() {
    if (trusting) return;
    const project = status?.working_dir;
    if (!project) {
      setTrustNotice({ tone: 'warning', text: t('mcp.projectUnknown') });
      return;
    }
    if (!status?.writable || loading || failed) return;
    setTrusting(true);
    setTrustNotice(null);
    try {
      const result = await postLiveMcpTrust(project);
      if (result.trusted || result.ok) {
        if (!result.ok) setTrustNotice({ tone: 'warning', text: t('mcp.trustReloadFailed', { project }) });
        refresh();
      } else {
        setTrustNotice({ tone: 'error', text: result.error || t('mcp.trustFailed', { project }) });
      }
    } catch (error) {
      if (error instanceof ApiCallError && error.status === 409) {
        setTrustNotice({ tone: 'warning', text: t('mcp.projectChanged', { project }) });
        refresh();
      } else {
        setTrustNotice({ tone: 'error', text: message(error) });
      }
    } finally {
      setTrusting(false);
    }
  }

  return {
    status, loading, failed, refresh,
    session: session?.session === sessionId ? session : null, switching, switchError, toggleSession,
    trusting, trustNotice, dismissTrustNotice: () => setTrustNotice(null), trust,
  };
}

export type McpState = ReturnType<typeof useMcp>;
