import type { SessionActivity, SessionMeta, SessionMetaWithProject } from '../api';

/** Waiting is a more specific state than an accepted, still-active turn. */
export function sessionActivityBadge(activity: SessionActivity | undefined, running: boolean, active: boolean): SessionActivity | undefined {
  if (activity === 'waiting') return 'waiting';
  if (running || activity === 'running') return 'running';
  return !active && activity === 'open' ? 'open' : undefined;
}

/**
 * What another front end changed about the rows of one project: whether the
 * session runs, and what it is called (a title arrives in the background, a
 * terminal renames). Nothing else is taken over, so rows never jump. The same
 * array comes back when nothing changed.
 */
export function mergeSessionActivity(
  current: SessionMetaWithProject[], hash: string, list: SessionMeta[],
): SessionMetaWithProject[] {
  const read = new Map(list.map((session) => [session.id, session]));
  let changed = false;
  const next = current.map((session) => {
    const now = session.project_hash === hash ? read.get(session.id) : undefined;
    if (!now) return session;
    const { activity, opens_in_place, in_terminal, unread, name } = now;
    if (activity === session.activity && opens_in_place === session.opens_in_place
      && in_terminal === session.in_terminal && unread === session.unread && name === session.name) return session;
    changed = true;
    return { ...session, activity, opens_in_place, in_terminal, unread, name };
  });
  return changed ? next : current;
}

/** At most one scan in flight. Teardown aborts it and rejects late results. */
export function pollSessionActivity<T>(options: {
  hashes: string[];
  delay: number;
  hidden: () => boolean;
  load: (hash: string, signal: AbortSignal) => Promise<T>;
  apply: (hash: string, value: T) => void;
  schedule: (task: () => void, delay: number) => () => void;
}): () => void {
  const controller = new AbortController();
  let cancelTimer: (() => void) | undefined;
  const tick = async () => {
    try {
      if (options.hidden()) return;
      for (const hash of options.hashes) {
        if (controller.signal.aborted) return;
        try {
          const value = await options.load(hash, controller.signal);
          if (controller.signal.aborted) return;
          options.apply(hash, value);
        } catch {
          // One failed project does not hide the other projects' activity.
        }
      }
    } finally {
      if (!controller.signal.aborted) cancelTimer = options.schedule(() => void tick(), options.delay);
    }
  };
  cancelTimer = options.schedule(() => void tick(), options.delay);
  return () => { controller.abort(); cancelTimer?.(); };
}
