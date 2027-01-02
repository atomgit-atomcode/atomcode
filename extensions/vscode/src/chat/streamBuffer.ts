export interface StreamBufferEvent {
  type: string;
  data: any;
}

/**
 * One tracker per stream or replay. Advance on the first model output after a
 * result, even when that round has no reasoning. Several results may belong
 * to the same batch, with starts/progress interleaved between them.
 */
export function createRoundTracker() {
  let round = 0;
  let visible = false;
  let afterResult = false;
  const batch = new Set<string>();
  return ({ type, data }: StreamBufferEvent) => {
    if (type === 'userMessage' || type === 'steered') {
      round = 0;
      visible = afterResult = false;
      batch.clear();
    } else if (type === 'toolResult') {
      afterResult = true;
    } else if (type === 'reasoning' || type === 'text' || type === 'toolBatchStart'
      || type === 'toolStart' || type === 'toolProgress' || type === 'artifactStart'
      || type === 'artifactContent' || type === 'artifactEnd') {
      const sameBatch = (type === 'toolStart' || type === 'toolProgress') && batch.has(data?.id);
      if (afterResult && !sameBatch && type !== 'toolProgress') {
        round++;
        visible = afterResult = false;
        batch.clear();
      }
      if (type === 'toolBatchStart') {
        for (const call of data?.calls ?? []) batch.add(call.id);
      }
      if (type !== 'reasoning') visible = true;
    }
    return { round, late: type === 'reasoning' && visible };
  };
}

export function lateReasoningFlags(buffer: StreamBufferEvent[]): boolean[] {
  const track = createRoundTracker();
  return buffer.map(evt => track(evt).late);
}

export function reasoningRounds(buffer: StreamBufferEvent[]): string[][] {
  const rounds: string[][] = [[]];
  const track = createRoundTracker();
  for (const evt of buffer) {
    const { round } = track(evt);
    if (evt.type === 'userMessage' || evt.type === 'steered') rounds.splice(0, rounds.length, []);
    if (round === rounds.length) rounds.push([]);
    if (evt.type === 'reasoning') rounds[round].push(evt.data.content);
  }
  return rounds;
}
