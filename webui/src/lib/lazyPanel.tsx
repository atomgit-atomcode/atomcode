import type { ComponentType } from 'preact';
import { Suspense, lazy } from 'preact/compat';
import { useEffect } from 'preact/hooks';
import { useT } from '../settings';
import { showToast } from './toast';

const pending = new Set<() => Promise<unknown>>();

/** Says why nothing opened and closes, rather than leaving a dead overlay. */
function LoadFailed({ onClose }: { onClose?: () => void }) {
  const t = useT();
  useEffect(() => { showToast(t('panel.loadFailed'), 'error'); onClose?.(); }, []);
  return null;
}

/**
 * A panel most visits never open, kept out of the first download.
 *
 * The page outlives the daemon that served it: after an upgrade the old chunk
 * names are gone, so a failed load is an expected case, not a crash. A failure
 * is not remembered — the next open asks again.
 */
export function lazyPanel<P extends object>(load: () => Promise<ComponentType<P>>): ComponentType<P> {
  const make = () => lazy(() => load().then(
    component => { pending.delete(load); return { default: component }; },
    error => {
      console.error('[webui] panel failed to load', error);
      Panel = make();
      return { default: LoadFailed as unknown as ComponentType<P> };
    },
  )) as unknown as ComponentType<P>;
  let Panel = make();
  pending.add(load);
  return function LazyPanel(props: P) {
    const Current = Panel;
    return <Suspense fallback={null}><Current {...props} /></Suspense>;
  };
}

/** Fetches the panels, and whatever else can wait, once the page is idle, so opening one does not wait. */
export function preloadPanels(also: (() => Promise<unknown>)[] = []) {
  const run = () => { for (const load of [...also, ...pending]) load().catch(() => { /* asked again when opened */ }); };
  if ('requestIdleCallback' in window) window.requestIdleCallback(run, { timeout: 5000 });
  else setTimeout(run, 2000);
}
