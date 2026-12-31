// What in config.toml did not take effect, as the daemon reported it when the
// file was last read: the terminal says it at startup, the page across its top.

export type ConfigProblem =
  /** Some settings were ignored; everything else in the file counts. */
  | { kind: 'ignored'; lines: string[] }
  /** The file could not be read at all, in the daemon's own words. */
  | { kind: 'unreadable'; message: string };

/** The warnings a person closed, so the same ones are not said on every load. */
const DISMISSED_KEY = 'atomcode.configNoticeDismissed';

let current: ConfigProblem | null = null;
const listeners = new Set<(problem: ConfigProblem | null) => void>();

function publish(problem: ConfigProblem | null) {
  current = problem;
  for (const listener of listeners) listener(problem);
}

function remember(lines: string[] | null) {
  try {
    if (lines) localStorage.setItem(DISMISSED_KEY, JSON.stringify(lines));
    else localStorage.removeItem(DISMISSED_KEY);
  } catch {
    /* private mode: it comes back next load, which is acceptable */
  }
}

function dismissed(lines: string[]): boolean {
  try {
    return localStorage.getItem(DISMISSED_KEY) === JSON.stringify(lines);
  } catch {
    return false;
  }
}

/** The file was read. An older daemon sends no warnings, which says nothing. */
export function configRead(warnings: string[] | undefined): void {
  const lines = warnings ?? [];
  // Once fixed it is news again if it comes back.
  if (!lines.length) remember(null);
  publish(lines.length && !dismissed(lines) ? { kind: 'ignored', lines } : null);
}

export function configUnreadable(message: string): void {
  publish({ kind: 'unreadable', message });
}

/** Closed for good when only some settings are ignored. An unreadable file
 *  leaves no model to talk to, so that is said again on the next load. */
export function dismissConfigProblem(): void {
  if (current?.kind === 'ignored') remember(current.lines);
  publish(null);
}

export function subscribeConfigProblem(listener: (problem: ConfigProblem | null) => void): () => void {
  listeners.add(listener);
  listener(current);
  return () => { listeners.delete(listener); };
}
