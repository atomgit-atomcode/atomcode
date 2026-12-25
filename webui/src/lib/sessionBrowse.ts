import type { SessionActivity } from '../api';

/** Navigation never leaves a conversation that would lose something by it
 *  (`holds`: a turn that cannot go on in the background, a queue), nor
 *  takes a session another runtime (a TUI in another terminal) holds: that one
 *  can only be watched, or forked. Anything else opens ready to type in. */
export function sessionSelectionDisposition(bound: string | null, selected: string, holds: boolean, held = false): 'return' | 'browse' | 'activate' {
  if (bound === selected) return 'return';
  return holds || held ? 'browse' : 'activate';
}

/** Whether a runtime this page cannot switch to holds the session. The daemon's
 *  own runtime is no obstacle to a `shared` (live) page, whatever it is doing:
 *  the switch joins it, and a question left there can be answered. A standalone page sends over `/chat`, which that runtime's lease refuses.
 *  `reachable`: the embedded terminal holds it and follows this page, so the
 *  switch brings it to the terminal's front, running or not. */
export function heldElsewhere(activity: SessionActivity | null | undefined, opensInPlace: boolean | undefined, shared: boolean, reachable = false): boolean {
  if (activity == null || reachable) return false;
  return !(shared && opensInPlace === true);
}

/** Whether the bound session's running turn can be left for the other one. A
 *  terminal with a question on its screen stays there, so what it holds itself
 *  (`inTerminal`) cannot be opened meanwhile; anything else opens beside it. */
export function leavesRunning(bound: { mayLeaveRunning: boolean; terminalAsks: boolean }, inTerminal: boolean): boolean {
  return bound.mayLeaveRunning && !(bound.terminalAsks && inTerminal);
}

/** The bound session must have been idle this long before a watched one takes
 *  its place: queued messages start their turn just after the previous ends. */
export const AUTO_CONTINUE_SETTLE_MS = 1_000;

/** Serialize refreshes and discard results after navigation or while history is
 * being read. A skipped/failed refresh never acknowledges the pending update. */
export function createBrowseRefresh<T>(options: {
  needed: () => boolean;
  ready: () => boolean;
  read: (signal: AbortSignal) => Promise<T>;
  apply: (value: T) => void;
}) {
  const controller = new AbortController();
  let inFlight = false;
  return {
    async run() {
      if (controller.signal.aborted || inFlight || !options.needed() || !options.ready()) return;
      inFlight = true;
      try {
        const value = await options.read(controller.signal);
        if (!controller.signal.aborted && options.ready()) options.apply(value);
      } catch { /* Keep the displayed page and retry the pending update. */ }
      finally { inFlight = false; }
    },
    stop() { controller.abort(); },
  };
}
