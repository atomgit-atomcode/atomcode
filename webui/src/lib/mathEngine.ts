import { useEffect, useState } from 'preact/hooks';
import type { MathEngine } from './markdownMath';

/**
 * KaTeX is a quarter of the page's script and most conversations hold no
 * formula, so it is fetched apart: when the page is idle, or at once when a
 * formula has to be drawn. Until then the formula shows as its source.
 */
let engine: MathEngine | null = null;
let loading: Promise<void> | null = null;
const waiting = new Set<() => void>();

export function loadMathEngine(): Promise<void> {
  loading ??= import('./mathEngineKatex').then(module => {
    engine = module.default;
    for (const ready of [...waiting]) ready();
  }).catch(error => {
    // Not remembered: the next formula asks again.
    loading = null;
    console.error('[webui] formula renderer failed to load', error);
  });
  return loading;
}

export function mathEngine(): MathEngine | null {
  if (!engine) void loadMathEngine();
  return engine;
}

/** Re-renders the caller once formulas can be drawn. */
export function useMathReady(): boolean {
  const [ready, setReady] = useState(engine !== null);
  useEffect(() => {
    if (ready) return;
    if (engine) { setReady(true); return; }
    const done = () => setReady(true);
    waiting.add(done);
    return () => { waiting.delete(done); };
  }, [ready]);
  return ready;
}
