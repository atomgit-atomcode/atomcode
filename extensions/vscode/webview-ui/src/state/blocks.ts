import { ChatMessage, MessageBlock } from './types';

export function blocksFromLegacyMessage(message: ChatMessage): MessageBlock[] {
  const blocks: MessageBlock[] = [];
  if (message.text) {
    blocks.push({ id: `${message.id}-text-0`, type: 'text', content: message.text });
  }
  for (const tool of message.toolCalls ?? []) {
    blocks.push({ id: `${message.id}-tool-${tool.id}`, type: 'tool', tool });
  }
  for (const artifact of message.artifacts ?? []) {
    blocks.push({ id: `${message.id}-artifact-${artifact.id}`, type: 'artifact', artifact });
  }
  if (message.permissionRequest) {
    blocks.push({ id: `${message.id}-permission-${message.permissionRequest.id}`, type: 'permission', request: message.permissionRequest });
  }
  return blocks;
}

/**
 * Effective round id for every block, in order.
 *
 * A tool block closes its round: blocks that follow it belong to the next
 * round. Explicit `block.round` (assigned while streaming) wins, so a late
 * reasoning block placed with the round it belongs to is not reclassified by
 * its physical position.
 */
export function blockRounds(blocks: MessageBlock[]): number[] {
  let nextRound = 0;
  return blocks.map((block) => {
    const round = block.round ?? nextRound;
    if (block.type === 'tool') {
      nextRound = round + 1;
    } else if (round > nextRound) {
      nextRound = round;
    }
    return round;
  });
}

/** Round a newly appended block belongs to. */
export function openRound(blocks: MessageBlock[], kind: 'tool' | 'content'): number {
  if (blocks.length === 0) return 0;
  const rounds = blockRounds(blocks);
  const last = blocks[blocks.length - 1];
  const lastRound = rounds[rounds.length - 1];
  if (last.internalOrigin) return lastRound + 1;
  if (kind === 'tool') return lastRound;
  return last.type === 'tool' ? lastRound + 1 : lastRound;
}

/**
 * Move reasoning blocks that sit at the tail after their round's visible
 * content back before that content. Unlike a raw "before last content block"
 * move, this respects tool round boundaries so reasoning is never pulled into
 * an earlier round.
 */
export function normalizeReasoningOrder(blocks: MessageBlock[], messageId: string): MessageBlock[] {
  // Read in arrival order. Popping the tail one chunk at a time reverses
  // consecutive late chunks (and repeatedly scans the entire message).
  const rounds = blockRounds(blocks);
  const first = new Map<number, number>();
  const reasoning = new Map<number, Extract<MessageBlock, { type: 'reasoning' }>>();
  blocks.forEach((block, i) => {
    const round = rounds[i];
    if (!first.has(round)) first.set(round, i);
    if (block.type !== 'reasoning') return;
    const prior = reasoning.get(round);
    if (prior) prior.content += block.content;
    else reasoning.set(round, { ...block, round, id: block.id || `${messageId}-reasoning-${i}` });
  });
  const result: MessageBlock[] = [];
  blocks.forEach((block, i) => {
    const round = rounds[i];
    const thought = reasoning.get(round);
    if (thought && first.get(round) === i) result.push(thought);
    if (block.type !== 'reasoning') result.push(block);
  });
  return result;
}

/**
 * Place a reasoning chunk inside its own round and return the next blocks.
 *
 * - Streaming: late reasoning never lands at the tail after the answer; it is
 *   merged into its round's reasoning box (before that round's visible blocks).
 * - Settled/history: restored segments stay at the front of the message,
 *   preserving their order, as before.
 */
export function placeReasoningBlock(message: ChatMessage, content: string): MessageBlock[] {
  if (!content) return message.blocks ? [...message.blocks] : blocksFromLegacyMessage(message);
  let blocks = message.blocks ? [...message.blocks] : blocksFromLegacyMessage(message);
  const internal = message.openInternalOrigin;
  if (internal) {
    const index = blocks.findIndex((block) => block.round === internal.round);
    const first = blocks[index];
    if (first?.type === 'reasoning') {
      blocks[index] = { ...first, content: first.content + content };
    } else {
      blocks.splice(index < 0 ? blocks.length : index, 0, {
        id: `${message.id}-reasoning-${blocks.length}`, type: 'reasoning', content,
        round: internal.round, internalOrigin: internal.origin,
      });
    }
    return blocks;
  }
  let mergedContent = content;

  // Fold a trailing reasoning block back into its round's reasoning box. If a
  // stale state left it after visible content, remove it and re-place below.
  const trailing = blocks[blocks.length - 1];
  if (trailing?.type === 'reasoning' && !trailing.internalOrigin) {
    const rounds = blockRounds(blocks);
    const trailingRound = rounds[rounds.length - 1];
    let visibleBeforeInRound = false;
    for (let i = blocks.length - 2; i >= 0; i -= 1) {
      if (rounds[i] !== trailingRound) continue;
      if (blocks[i].type !== 'reasoning') { visibleBeforeInRound = true; break; }
    }
    mergedContent = trailing.content + mergedContent;
    blocks = blocks.slice(0, -1);
    if (!visibleBeforeInRound) {
      return [...blocks, { ...trailing, content: mergedContent }];
    }
  }

  const insert = (list: MessageBlock[], index: number, round: number): MessageBlock[] => [
    ...list.slice(0, index),
    { id: `${message.id}-reasoning-${message.blocks?.length ?? blocks.length}`, round, type: 'reasoning' as const, content: mergedContent },
    ...list.slice(index),
  ];
  const roundAt = (list: MessageBlock[], index: number): number => {
    const rounds = blockRounds(list);
    return index < 0 || index >= list.length ? (rounds.length ? rounds[rounds.length - 1] : 0) : rounds[index];
  };

  if (!message.streaming) {
    const idx = blocks.findIndex((block) => block.type !== 'reasoning');
    if (idx >= 0) {
      // Restored reasoning always precedes the answer content of a settled
      // message; further segments insert after earlier restored ones.
      const round = roundAt(blocks, idx);
      return insert(blocks, idx, round);
    }
    return insert(blocks, blocks.length, 0);
  }

  // Streaming: reasoning belongs to the currently open round.
  const rounds = blockRounds(blocks);
  const open = openRound(blocks, 'content');
  let firstVisibleInRound = -1;
  let existingReasoningInRound = -1;
  for (let i = 0; i < blocks.length; i += 1) {
    if (rounds[i] !== open) continue;
    if (blocks[i].type === 'reasoning') {
      if (existingReasoningInRound < 0) existingReasoningInRound = i;
    } else if (firstVisibleInRound < 0) {
      firstVisibleInRound = i;
    }
  }
  if (
    existingReasoningInRound >= 0
    && (firstVisibleInRound < 0 || existingReasoningInRound < firstVisibleInRound)
  ) {
    return blocks.map((block, index) => index === existingReasoningInRound
      ? { ...block, type: 'reasoning' as const, content: (block as { content: string }).content + mergedContent }
      : block);
  }
  if (firstVisibleInRound >= 0) {
    return insert(blocks, firstVisibleInRound, open);
  }
  return insert(blocks, blocks.length, open);
}
