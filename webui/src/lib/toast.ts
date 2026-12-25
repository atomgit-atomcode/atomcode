/** Transient messages with no place of their own on the page. */
export type ToastTone = 'info' | 'success' | 'warning' | 'error';
export interface ToastItem { id: number; tone: ToastTone; text: string }

/** More than this at once is a wall, not a message: the oldest goes first. */
export const MAX_TOASTS = 3;
let sequence = 0;
let items: ToastItem[] = [];
const listeners = new Set<(items: ToastItem[]) => void>();

function publish(next: ToastItem[]) {
  items = next;
  for (const listener of listeners) listener(items);
}

/** The same message said twice is shown once, as the newer one. */
export function showToast(text: string, tone: ToastTone = 'info'): number {
  const id = ++sequence;
  publish([...items.filter(item => item.text !== text || item.tone !== tone), { id, tone, text }].slice(-MAX_TOASTS));
  return id;
}

export function dismissToast(id: number) {
  if (items.some(item => item.id === id)) publish(items.filter(item => item.id !== id));
}

export function subscribeToasts(listener: (items: ToastItem[]) => void): () => void {
  listeners.add(listener);
  listener(items);
  return () => { listeners.delete(listener); };
}

/** An error stays long enough to read and act on. */
export const toastDuration = (tone: ToastTone) => tone === 'error' ? 8000 : 4000;
