/** A session is called `session-<id>` until its first turn names it; that is an
 * identifier, not a title worth showing. */
export function sessionLabel(session: { id: string; name?: string }, unnamed: string): string {
  return !session.name || session.name === `session-${session.id}` || /^session-(\d+|[0-9a-f]{8}-[0-9a-f-]+)$/.test(session.name)
    ? unnamed : session.name;
}
