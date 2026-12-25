import { createPortal } from 'preact/compat';
import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { getCodingPlanQuota, type QuotaWindow } from '../api';
import { useT } from '../settings';

function level(left: number) {
  return left === 0 ? 3 : left <= 5 ? 2 : left <= 20 ? 1 : 0;
}

// Account-wide CodingPlan limits, independent of the selected model and its context.
export function useQuota(account: string | null, running: boolean) {
  const [snapshot, setSnapshot] = useState<{ account: string; windows: QuotaWindow[]; plan?: string }>();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [notice, setNotice] = useState(false);
  const refresh = useRef(() => {});
  const wasRunning = useRef(running);

  useEffect(() => {
    setSnapshot(undefined);
    setNotice(false);
    setFailed(false);
    setBusy(false);
    if (account === null) return;
    const owner = account;
    let active = true;
    let pending: AbortController | undefined;
    let lastLevel = 0;
    let dismiss = 0;
    let lastRead = 0;
    async function load() {
      if (document.hidden || pending || !active) return;
      lastRead = Date.now();
      pending = new AbortController();
      const timeout = window.setTimeout(() => pending?.abort(), 10000);
      setBusy(true);
      try {
        const data = await getCodingPlanQuota(pending.signal);
        if (!active) return;
        setFailed(false);
        setSnapshot({ account: owner, ...data });
        const next = level(data.windows[0]?.remaining_percent ?? 100);
        if (next > lastLevel) {
          setNotice(true);
          clearTimeout(dismiss);
          dismiss = window.setTimeout(() => setNotice(false), 5000);
        } else if (!next) setNotice(false);
        lastLevel = next;
      } catch {
        if (active) setFailed(true);
      } finally {
        clearTimeout(timeout);
        pending = undefined;
        if (active) setBusy(false);
      }
    }
    refresh.current = load;
    const resume = () => { if (Date.now() - lastRead > 10000) void load(); };
    document.addEventListener('visibilitychange', resume);
    const poll = window.setInterval(resume, 60000);
    void load();
    return () => {
      active = false;
      pending?.abort();
      clearInterval(poll);
      clearTimeout(dismiss);
      document.removeEventListener('visibilitychange', resume);
    };
  }, [account]);

  useEffect(() => {
    const finished = wasRunning.current && !running;
    wasRunning.current = running;
    if (!finished) return;
    const timer = window.setTimeout(() => refresh.current(), 1000);
    return () => clearTimeout(timer);
  }, [running]);

  const current = snapshot?.account === account ? snapshot : undefined;
  return { ...current, busy, failed, notice, setNotice, refresh };
}

export function QuotaRing({ quota }: { quota: ReturnType<typeof useQuota> }) {
  const t = useT();
  const { windows = [], busy, failed, notice, setNotice, refresh } = quota;
  const [open, setOpen] = useState(false);
  const [hover, setHover] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    if (!open && !hover) return;
    const close = () => { setOpen(false); setHover(false); };
    const outside = (e: Event) => {
      if (!button.current?.contains(e.target as Node) && !panel.current?.contains(e.target as Node)) close();
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key === 'Escape') { button.current?.focus(); close(); }
    };
    if (open && button.current?.matches(':focus-visible')) panel.current?.querySelector('button')?.focus({ preventScroll: true });
    document.addEventListener('pointerdown', outside);
    document.addEventListener('focusin', outside);
    document.addEventListener('keydown', escape);
    window.addEventListener('resize', close);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('focusin', outside);
      document.removeEventListener('keydown', escape);
      window.removeEventListener('resize', close);
    };
  }, [open, hover]);

  const main = windows[0];
  if (!main && !failed) return null;
  const left = failed ? 100 : main.remaining_percent;
  const label = (w: QuotaWindow) => t('quota.window', { hours: w.window_hours });
  const remaining = (n: number) => n === 0 ? t('quota.empty')
    : t('quota.left', { value: n < 1 ? '<1' : Math.ceil(n * 10) / 10 });
  const summary = failed ? t('quota.unavailable') : label(main) + ' · ' + remaining(left);
  const rect = (open || hover) && button.current?.getBoundingClientRect();
  const style = rect ? {
    left: Math.max(8, Math.min(rect.right - (open ? 240 : 148), window.innerWidth - 248)),
    bottom: window.innerHeight - rect.top + 6,
  } : {};
  return (
    <>
      <button type="button" ref={button} class="sidebar-icon-btn quota-ring" data-level={level(left)}
        aria-label={t('quota.title') + ' · ' + summary} aria-expanded={open}
        onMouseEnter={() => setHover(true)} onMouseLeave={() => setHover(false)}
        onFocus={e => setHover(e.currentTarget.matches(':focus-visible'))} onBlur={() => setHover(false)}
        onClick={() => { setOpen(!open); setHover(false); setNotice(false); }}>
        <svg viewBox="0 0 20 20" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="2">
          <circle cx="10" cy="10" r="8.5" opacity={left === 0 ? 0.65 : 0.22} />
          {!failed && left > 0 && <circle cx="10" cy="10" r="8.5" pathLength="100"
            stroke-dasharray={left + ' 100'} transform="rotate(-90 10 10)" stroke-linecap="round" />}
          {failed ? <path d="M10 5v6m0 2v2" /> : <path d="M10 6.5 13.5 10 10 13.5 6.5 10Z" fill="currentColor" stroke="none" />}
        </svg>
      </button>
      {open ? createPortal(
        <div ref={panel} class="quota-panel" style={style} role="region" aria-label={t('quota.title')}>
          <div class="quota-row"><strong>{t('quota.title')}</strong>
            <button type="button" class="sidebar-icon-btn" aria-label={t('quota.refresh')}
              disabled={busy} onClick={() => refresh.current()}>
              <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" aria-hidden="true">
                <path d="M16 8a6.4 6.4 0 1 0 0 5M16 3v5h-5" />
              </svg>
            </button>
          </div>
          {failed ? t('quota.unavailable') : windows.map(w => (
            <div class="quota-window" data-level={level(w.remaining_percent)} key={w.window_hours}>
              <div class="quota-row"><span>{label(w)}</span><strong>{remaining(w.remaining_percent)}</strong></div>
              <div class="quota-track"><div style={{ width: w.remaining_percent + '%' }} /></div>
              <div class="quota-reset">{w.next_reset_display ? t('quota.reset', { time: w.next_reset_display })
                : w.seconds_until_reset > 0 ? t('quota.minutes', { minutes: Math.ceil(w.seconds_until_reset / 60) })
                : w.reset_label}</div>
            </div>
          ))}
        </div>, document.body)
        : (hover || notice) && createPortal(
          <div class="quota-hint" role={notice ? 'status' : 'tooltip'} style={style}>
            {notice ? 'CodingPlan · ' : ''}{summary}
          </div>, document.body)}
    </>
  );
}
