/** Do not fetch a second transcript before its shared-runtime switch succeeds.
 *  Recheck navigation after awaiting: A -> B -> A must not revive B's load. */
export async function loadAfterSessionSwitch<T>(
  accepted: Promise<boolean> | undefined,
  current: () => boolean,
  load: () => Promise<T>,
): Promise<T | undefined> {
  if (accepted && !await accepted) return;
  if (!current()) return;
  return load();
}

export type InitialHistoryState = 'metadata' | 'loading' | 'ready' | 'failed' | 'cached';

/** An empty array confirms a blank conversation. A failed or malformed read
 *  cannot do that, nor may it erase a conversation already on screen. */
export async function readHistoryPage<T extends { messages: unknown[] }>(
  read: () => Promise<T>,
  hasCache: boolean,
): Promise<{ state: 'ready'; detail: T } | { state: 'cached' | 'failed' }> {
  try {
    const detail = await read();
    if (Array.isArray(detail?.messages)) return { state: 'ready', detail };
  } catch {
    // The caller owns the abort signal and checks for superseded reads.
  }
  return { state: hasCache ? 'cached' : 'failed' };
}
