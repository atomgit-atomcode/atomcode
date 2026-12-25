export interface StreamBufferEvent {
  type: string;
  data: any;
}

/** First event index of the current round (after the last tool/user boundary). */
export function currentRoundStart(buffer: StreamBufferEvent[]): number {
  for (let i = buffer.length - 1; i >= 0; i -= 1) {
    const type = buffer[i].type;
    if (type === 'toolResult' || type === 'userMessage') return i + 1;
  }
  return 0;
}

function isVisibleRoundEvent(type: string): boolean {
  return type === 'text'
    || type === 'toolBatchStart'
    || type === 'toolStart'
    || type === 'toolProgress'
    || type === 'artifactStart'
    || type === 'artifactContent'
    || type === 'artifactEnd';
}

/**
 * Append a reasoning chunk to the event buffer and report whether it arrived
 * after the current round already emitted visible output (text/tool/artifact).
 *
 * Normal pre-answer reasoning appends at the tail and streams live. Late
 * reasoning is still buffered (so history reload keeps the thinking with its
 * round) but must not be delivered live behind the answer.
 */
export function appendReasoningEvent<T extends StreamBufferEvent>(
  buffer: T[],
  makeEvent: (content: string) => T,
  content: string,
): { buffer: T[]; late: boolean } {
  const start = currentRoundStart(buffer);
  let late = false;
  for (let i = start; i < buffer.length; i += 1) {
    if (isVisibleRoundEvent(buffer[i].type)) {
      late = true;
      break;
    }
  }
  return { buffer: [...buffer, makeEvent(content)], late };
}

/**
 * Flag reasoning events that arrive after visible output in their round.
 * Replay uses the same rule as live forwarding so a resumed panel never sees
 * a trailing reasoning block behind the answer.
 */
export function lateReasoningFlags(buffer: StreamBufferEvent[]): boolean[] {
  const flags = new Array<boolean>(buffer.length).fill(false);
  let visible = false;
  for (let i = 0; i < buffer.length; i += 1) {
    const type = buffer[i].type;
    if (type === 'toolResult' || type === 'userMessage') {
      visible = false;
    } else if (type === 'reasoning') {
      if (visible) flags[i] = true;
    } else if (isVisibleRoundEvent(type)) {
      visible = true;
    }
  }
  return flags;
}

/**
 * Split a finished turn's buffer into reasoning rounds (one per assistant
 * message in persisted history). A round ends at its tool results; reasoning
 * that arrived after text in the same round stays with that round.
 */
export function reasoningRounds(buffer: StreamBufferEvent[]): string[][] {
  const rounds: string[][] = [[]];
  let afterToolResult = false;
  for (const evt of buffer) {
    if (evt.type === 'reasoning') {
      if (afterToolResult) { rounds.push([]); afterToolResult = false; }
      rounds[rounds.length - 1].push(evt.data?.content ?? '');
    } else if (evt.type === 'toolResult') {
      afterToolResult = true;
    } else if (evt.type === 'text' || evt.type === 'toolStart' || evt.type === 'toolBatchStart') {
      afterToolResult = false;
    }
  }
  return rounds;
}
