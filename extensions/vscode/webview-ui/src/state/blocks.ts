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
  let result = [...blocks];
  while (result.length > 0 && result[result.length - 1].type === 'reasoning') {
    const trailing = result[result.length - 1];
    const rounds = blockRounds(result);
    const round = rounds[rounds.length - 1];
    result = result.slice(0, -1);
    const remainingRounds = blockRounds(result);
    let firstVisible = -1;
    let existingReasoning = -1;
    for (let i = 0; i < result.length; i += 1) {
      if (remainingRounds[i] !== round) continue;
      if (result[i].type === 'reasoning') {
        if (existingReasoning < 0) existingReasoning = i;
      } else if (firstVisible < 0) {
        firstVisible = i;
      }
    }
    if (firstVisible < 0) {
      // The message ends mid-think (no visible content in this round yet):
      // the trailing reasoning block is already in its proper place.
      result = [...result, { ...trailing, round }];
      break;
    }
    if (existingReasoning >= 0 && existingReasoning < firstVisible) {
      result = result.map((block, index) => index === existingReasoning
        ? { ...block, type: 'reasoning' as const, content: (block as { content: string }).content + trailing.content }
        : block);
      continue;
    }
    result = [
      ...result.slice(0, firstVisible),
      {
        id: trailing.id || `${messageId}-reasoning-${result.length}`,
        round,
        type: 'reasoning' as const,
        content: trailing.content,
      },
      ...result.slice(firstVisible),
    ];
  }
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
  let mergedContent = content;

  // Fold a trailing reasoning block back into its round's reasoning box. If a
  // stale state left it after visible content, remove it and re-place below.
  const trailing = blocks[blocks.length - 1];
  if (trailing?.type === 'reasoning') {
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
  const last = blocks[blocks.length - 1];
  const open = last ? (last.type === 'tool' ? rounds[rounds.length - 1] + 1 : rounds[rounds.length - 1]) : 0;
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
