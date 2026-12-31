interface TurnRow {
  role: string;
  ts?: number;
  /** Known while it streams: the live events opened a turn without a message. */
  selfStarted?: boolean;
  replyId?: string;
  parts?: readonly unknown[];
  archiveKey?: string;
  turnId?: number;
  /** Known while it streams: sent into the turn under way, or opening one. */
  joinsTurn?: boolean;
  retainedHistory?: boolean;
}

/** Replies that opened a turn nobody typed: a finished background command woke
 * the agent, or `/loop` came round again. Nothing in the timeline separates such
 * a turn from the one before it, so without this they read as one long turn and
 * the earlier answer folds away as a step of the later one.
 *
 * A turn seen live is marked. In stored history a reply's time is the end of its
 * turn, the same for every row of that turn, so a row that ends at another time
 * (or has not ended) after one that did belongs to a new turn. A long reply split
 * into display rows carries the time on its last row only, hence the look ahead;
 * rows without any time stay together. */
export function selfStartedTurns(messages: readonly TurnRow[]): Set<number> {
  const ends = new Array<number | undefined>(messages.length);
  let next: number | undefined;
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const { role, ts } = messages[index];
    if (role === 'user') next = undefined;
    else if (role === 'assistant') ends[index] = next = ts ?? next;
  }
  const result = new Set<number>();
  let previous = -1;
  messages.forEach(({ role, selfStarted, replyId, parts, archiveKey }, index) => {
    if (role === 'user') previous = -1;
    if (role !== 'assistant') return;
    if (previous >= 0 && (selfStarted ? messages[previous].replyId !== replyId
      : ends[previous] !== undefined && ends[index] !== ends[previous])) result.add(index);
    // An empty row answered nothing: a message sent into a turn that ended first
    // waits there, and the next reply is still the answer to it.
    if (!parts || parts.length > 0 || archiveKey) previous = index;
  });
  return result;
}

/** Messages sent into a turn that was running. They are part of it: it has one
 * process, one time and one answer, however often the person spoke in between.
 *
 * Stored history gives them the turn's ID. Live they are marked as they come, for
 * the server names no turn with them; one that came too late to be taken in opens
 * the next turn, whose reply is then marked as nobody's. */
export function joinedMessages(messages: readonly TurnRow[]): Set<number> {
  const selfStarted = selfStartedTurns(messages);
  const result = new Set<number>();
  let opener: TurnRow | undefined;
  let begun = false;
  /** The first joined message that nothing has answered yet. */
  let waiting = -1;
  messages.forEach((message, index) => {
    if (message.role === 'assistant') {
      if (selfStarted.has(index)) { opener = undefined; begun = false; }
      if (message.selfStarted && waiting >= 0) { result.delete(waiting); opener = messages[waiting]; }
      if (!message.parts || message.parts.length > 0 || message.archiveKey) { begun = true; waiting = -1; }
    } else if (message.role === 'user' && !message.retainedHistory) {
      if (begun && (message.joinsTurn ?? (message.turnId != null && message.turnId === opener?.turnId))) {
        result.add(index);
        if (waiting < 0) waiting = index;
      } else { opener = message; begun = true; waiting = -1; }
    }
  });
  return result;
}
