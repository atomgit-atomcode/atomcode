import type { ImageData } from '../api.ts';

const KEY = 'atomcode.relayDraft.v1';
export const BEFORE_REPAIR = 'atomcode:before-relay-pairing';

// Only the composer can decide whether navigating away is safe: it adds its
// answer to the event's list. Never put draft text, images or credentials in
// an event, URL or history entry.
export async function canReplacePairing(): Promise<boolean> {
  const answers: Promise<boolean>[] = [];
  window.dispatchEvent(new CustomEvent(BEFORE_REPAIR, { detail: answers }));
  return (await Promise.all(answers)).every(Boolean);
}

export interface RelayDraft {
  routeTag: string | null;
  session: string | null;
  text: string;
  images: ImageData[];
  uncertain: boolean;
}

export function saveRelayDraft(value: RelayDraft): boolean {
  try {
    const serialized = JSON.stringify({ ...value, expires: Date.now() + 600000 });
    sessionStorage.setItem(KEY, serialized);
    return sessionStorage.getItem(KEY) === serialized;
  } catch { return false; }
}

export function takeRelayDraft(): RelayDraft | null {
  try {
    const serialized = sessionStorage.getItem(KEY);
    if (!serialized) return null;
    sessionStorage.removeItem(KEY);
    const value = JSON.parse(serialized);
    if (!value || !Number.isFinite(value.expires) || value.expires <= Date.now()
      || typeof value.text !== 'string' || !Array.isArray(value.images)
      || !value.images.every((img: ImageData) => img && typeof img.data === 'string'
        && typeof img.media_type === 'string' && /^image\/[a-z0-9.+-]+$/i.test(img.media_type))) return null;
    return value;
  } catch { return null; }
}
