/** Which windows of this browser the terminal currently follows.
 *
 *  A window showing the terminal's own session takes the terminal along when it
 *  navigates. With a second such window open that would drag the other one to a
 *  conversation nobody chose there, so then the navigating window goes on alone
 *  and both the terminal and the other window stay (#1905). */
type Said = { from: string; follows: boolean } | { from: string; ask: true };

export interface FollowChannel {
  postMessage(message: Said): void;
  onmessage: ((event: { data: Said }) => void) | null;
}

export function createTerminalFollow(self: string, channel: FollowChannel | null) {
  const others = new Set<string>();
  let follows = false;
  const announce = () => channel?.postMessage({ from: self, follows });
  if (channel) {
    channel.onmessage = ({ data }) => {
      if (!data || data.from === self) return;
      if ('ask' in data) { if (follows) announce(); return; }
      if (data.follows) others.add(data.from);
      else others.delete(data.from);
    };
    channel.postMessage({ from: self, ask: true });
  }
  return {
    set(next: boolean) {
      if (next === follows) return;
      follows = next;
      announce();
    },
    /** Going away, or back from the page cache: neither changes what it shows. */
    leave() { channel?.postMessage({ from: self, follows: false }); },
    comeBack() { announce(); channel?.postMessage({ from: self, ask: true }); },
    /** Whether navigating here should take the terminal along. */
    leads: () => follows && others.size === 0,
  };
}

function open() {
  const self = `${Date.now()}-${Math.random()}`;
  let channel: FollowChannel | null = null;
  try { channel = new BroadcastChannel('atomcode-terminal-follow') as unknown as FollowChannel; } catch { /* This window only. */ }
  const follow = createTerminalFollow(self, channel);
  if (typeof window !== 'undefined') {
    window.addEventListener('pagehide', () => follow.leave());
    window.addEventListener('pageshow', (event) => { if (event.persisted) follow.comeBack(); });
  }
  return follow;
}

let shared: ReturnType<typeof createTerminalFollow> | undefined;
export const terminalFollow = () => (shared ??= open());
