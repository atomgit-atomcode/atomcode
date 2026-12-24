import type { ImageData } from '../api';

/** Issue #1909: putting queued messages the live runtime withdrew back into
 *  the composer, and remembering which of them this tab queued. */

/** Put `restored` at the head of the composer.
 *
 *  What was handed back before is older: while it still opens the composer, as
 *  whole lines, `restored` goes after it, so messages handed back in separate
 *  batches (a steer a stop withdrew, then the rest of the queue) keep the order
 *  they were queued in. Returns the new composer text and the new head. */
export function handBackDraft(
  current: string,
  head: string,
  restored: string,
): { input: string; head: string } {
  const stillThere = head !== ''
    && current.startsWith(head)
    && (current.length === head.length || current[head.length] === '\n');
  const [nextHead, rest] = stillThere
    ? [head + '\n' + restored, current.slice(head.length + 1)]
    : [restored, current];
  return { input: rest ? nextHead + '\n' + rest : nextHead, head: nextHead };
}

export interface OwnQueuedEntry {
  text: string;
  images: ImageData[];
  /** The session it is queued in. */
  session?: string | null;
}

type StorageLike = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;

const STORAGE_KEY = 'atomcode.live.ownQueued';
/** A receipt answered while the page was away is never crossed off: keep the
 *  newest few rather than let them pile up. */
const MAX_ENTRIES = 50;

/** The messages this tab queued and that are not answered yet.
 *
 *  Kept in the tab's `sessionStorage` so a reload still knows which withdrawals
 *  are its own to hand back. That storage is per tab, so another tab never
 *  restores them a second time. */
export class OwnQueued {
  private entries = new Map<string, OwnQueuedEntry>();
  /** Ids read back from storage, or of a session this page left: their answer
   *  may have come while the page was away, so they are restored only on a
   *  withdrawal the runtime still sends, or on a session switch while still
   *  listed as waiting. */
  private carried = new Set<string>();

  private readonly storage?: StorageLike;

  constructor(storage?: StorageLike) {
    this.storage = storage;
    try {
      const saved: unknown = JSON.parse(storage?.getItem(STORAGE_KEY) ?? '[]');
      if (!Array.isArray(saved)) return;
      for (const item of saved) {
        if (!Array.isArray(item) || typeof item[0] !== 'string') continue;
        const entry = item[1] as Partial<OwnQueuedEntry> | undefined;
        if (typeof entry?.text !== 'string') continue;
        this.entries.set(item[0], {
          text: entry.text,
          images: Array.isArray(entry.images) ? entry.images : [],
          session: typeof entry.session === 'string' ? entry.session : null,
        });
        this.carried.add(item[0]);
      }
    } catch { /* unreadable: start empty */ }
  }

  has(id: string): boolean {
    return this.entries.has(id);
  }

  /** Take one the runtime handed back. */
  take(id: string): OwnQueuedEntry | undefined {
    const entry = this.entries.get(id);
    this.delete(id);
    return entry;
  }

  /** This page goes elsewhere while the queue stays where it is. */
  leave() {
    for (const id of this.entries.keys()) this.carried.add(id);
  }

  set(id: string, text: string, images: ImageData[], session: string | null = null) {
    this.entries.delete(id);
    this.entries.set(id, { text, images, session });
    this.carried.delete(id);
    while (this.entries.size > MAX_ENTRIES) {
      const oldest = this.entries.keys().next().value as string;
      this.entries.delete(oldest);
      this.carried.delete(oldest);
    }
    this.save();
  }

  delete(id: string) {
    if (!this.entries.delete(id)) return;
    this.carried.delete(id);
    this.save();
  }

  /** The runtime withdrew this tab's messages without a word (a session
   *  switch): everything still owed, in the order it was queued. One carried
   *  over a reload counts only if `waiting` still lists it. Those queued in
   *  another session than `session` are not concerned. */
  takeAll(waiting: ReadonlySet<string>, session: string | null = null): OwnQueuedEntry[] {
    const back: OwnQueuedEntry[] = [];
    for (const [id, entry] of [...this.entries]) {
      if (session && entry.session && entry.session !== session) continue;
      if (!this.carried.has(id) || waiting.has(id)) back.push(entry);
      this.entries.delete(id);
      this.carried.delete(id);
    }
    this.save();
    return back;
  }

  private save() {
    if (!this.storage) return;
    const all = [...this.entries];
    try {
      if (all.length === 0) {
        this.storage.removeItem(STORAGE_KEY);
        return;
      }
      this.storage.setItem(STORAGE_KEY, JSON.stringify(all));
    } catch {
      // Pictures can exceed the quota. The words still matter more: a
      // withdrawal carries both back anyway, and only a session switch after
      // a reload would lose the pictures.
      try {
        this.storage.setItem(
          STORAGE_KEY,
          JSON.stringify(all.map(([id, entry]) => [id, { ...entry, images: [] }])),
        );
      } catch { /* memory-only */ }
    }
  }
}

/** This tab's `sessionStorage`, when the page may use it. */
export function tabStorage(): StorageLike | undefined {
  try { return sessionStorage; } catch { return undefined; }
}
