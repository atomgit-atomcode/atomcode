/** Which windows of this browser the terminal currently follows.
 *
 *  A window showing the terminal's own session takes the terminal along when it
 *  navigates. With a second such window open that would drag the other one to a
 *  conversation nobody chose there, so then the navigating window goes on alone
 *  and both the terminal and the other window stay (#1905). */
type Said = { from: string; follows: boolean; lock?: string } | { from: string; ask: true };

export interface FollowChannel {
  postMessage(message: Said): void;
  onmessage: ((event: { data: Said }) => void) | null;
}

export function createTerminalFollow(self: string, channel: FollowChannel | null, locks?: LockManager) {
  const others = new Map<string, string | undefined>();
  let follows = false;
  let present = true;
  let generation = 0;
  let acquiring = false;
  let lock: string | undefined;
  let release: (() => void) | undefined;
  const announce = () => channel?.postMessage({ from: self, follows: present && follows, lock });

  // Only advertise a subscription once it can be watched, even if the tab
  // crashes immediately after announcing itself.
  // Unlike a heartbeat, the lock survives timer throttling in a background tab.
  function update() {
    const current = ++generation;
    release?.();
    release = undefined;
    lock = undefined;
    acquiring = false;
    if (!channel || !locks || !present || !follows) { announce(); return; }
    acquiring = true;
    const name = `atomcode-terminal-follow:${self}:${current}`;
    void locks.request(name, () => {
      if (current !== generation) return;
      acquiring = false;
      lock = name;
      const held = new Promise<void>(resolve => { release = resolve; });
      announce();
      return held;
    }).catch(() => {
      if (current !== generation) return;
      acquiring = false;
      announce(); // Locks denied: keep the channel-only behaviour.
    });
  }

  if (channel) {
    channel.onmessage = ({ data }) => {
      if (!data || data.from === self) return;
      if ('ask' in data) { if (present && follows && !acquiring) announce(); return; }
      if (!data.follows) { others.delete(data.from); return; }
      if (others.has(data.from) && others.get(data.from) === data.lock) return;
      others.set(data.from, data.lock);
      // A crash skips pagehide. The browser still releases the exclusive lock,
      // allowing all waiting windows to forget this particular subscription.
      if (locks && typeof data.lock === 'string' && data.lock.startsWith(`atomcode-terminal-follow:${data.from}:`)) {
        void locks.request(data.lock, { mode: 'shared' }, () => {
          if (others.get(data.from) === data.lock) others.delete(data.from);
        }).catch(() => { /* Keep counting this window until it says it left. */ });
      }
    };
    channel.postMessage({ from: self, ask: true });
  }
  return {
    set(next: boolean) {
      if (next === follows) return;
      follows = next;
      update();
    },
    leave() { present = false; update(); },
    comeBack() {
      present = true;
      update();
      channel?.postMessage({ from: self, ask: true });
    },
    leads: () => present && follows && others.size === 0,
  };
}

function open() {
  const self = `${Date.now()}-${Math.random()}`;
  let channel: FollowChannel | null = null;
  try { channel = new BroadcastChannel('atomcode-terminal-follow') as unknown as FollowChannel; } catch { /* This window only. */ }
  let locks: LockManager | undefined;
  try { locks = navigator.locks; } catch { /* Unavailable in some browser contexts. */ }
  const follow = createTerminalFollow(self, channel, locks);
  if (typeof window !== 'undefined') {
    window.addEventListener('pagehide', () => follow.leave());
    window.addEventListener('pageshow', (event) => { if (event.persisted) follow.comeBack(); });
  }
  return follow;
}

let shared: ReturnType<typeof createTerminalFollow> | undefined;
export const terminalFollow = () => (shared ??= open());
