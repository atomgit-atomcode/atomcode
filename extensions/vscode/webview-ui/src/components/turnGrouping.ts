import { ChatMessage, MessageBlock } from '../state/types';
import { blockRounds, blocksFromLegacyMessage } from '../state/blocks';
import { shouldRenderToolCall } from '../state/todo';

export interface TurnBlockEntry {
  block: MessageBlock;
  messageId: string;
}

export interface TurnGroups {
  processBlocks: TurnBlockEntry[];
  answerItems: TurnBlockEntry[];
  answerTextParts: string[];
}

function allBlocks(message: ChatMessage): MessageBlock[] {
  return message.blocks?.length ? message.blocks : blocksFromLegacyMessage(message);
}

function visible(block: MessageBlock): boolean {
  return block.type !== 'tool' || shouldRenderToolCall(block.tool);
}

export function filteredBlocks(message: ChatMessage): MessageBlock[] {
  return allBlocks(message).filter(visible);
}

interface TurnEntry {
  block: MessageBlock;
  messageIndex: number;
  round: number;
  /** Runtime marked this block/message as an internal round (e.g. verification). */
  internal: boolean;
}

function turnEntries(messages: ChatMessage[], blocks: MessageBlock[][]): TurnEntry[] {
  const entries: TurnEntry[] = [];
  blocks.forEach((messageBlocks, messageIndex) => {
    const message = messages[messageIndex];
    const rounds = blockRounds(messageBlocks);
    messageBlocks.forEach((block, index) => {
      entries.push({
        block,
        messageIndex,
        round: rounds[index],
        internal: block.internalOrigin !== undefined || message.verificationRound === true,
      });
    });
  });
  return entries;
}

function isVisibleText(entry: TurnEntry): boolean {
  return !entry.internal && entry.block.type === 'text' && entry.block.content.trim().length > 0;
}

function verifiedChecks(checks: TurnEntry[]): boolean {
  return checks.length > 0 && checks.every(({ block }) =>
    block.type === 'tool'
    && block.tool.status === 'done'
    && block.tool.success === true
    && block.tool.output !== undefined);
}

// Live messages span tool rounds, while history has one message per round.
// The final answer is the last non-internal round (within the last message that
// carries visible text) holding a non-empty text block. Round membership comes
// from explicit block.round when streaming set it, otherwise from tool
// boundaries; either way a reasoning block cannot move an answer into the
// process fold.
//
// A summary written before runtime-marked internal rounds (automatic
// verification) stays visible when every internal check succeeded and the only
// thing between it and the final confirmation is those internal rounds. A
// normal tool run, a failed check or an adjacent reply may instead be a
// correction, so the walk stops there and keeps only the final round.
function answerBlocks(messages: ChatMessage[], blocks: MessageBlock[][]): Set<MessageBlock> {
  const answer = new Set<MessageBlock>();
  const entries = turnEntries(messages, blocks);

  let anchor = -1;
  for (let index = entries.length - 1; index >= 0; index--) {
    if (isVisibleText(entries[index])) {
      anchor = index;
      break;
    }
  }
  if (anchor < 0) return answer;

  const anchorMessage = entries[anchor].messageIndex;
  const anchorRound = entries[anchor].round;
  for (const entry of entries) {
    if (entry.messageIndex === anchorMessage
      && entry.round === anchorRound
      && isVisibleText(entry)) {
      answer.add(entry.block);
    }
  }

  // Find where the answer round starts, then cross runtime-marked internal
  // rounds only. Anything else ends the rescue.
  const firstAnchor = entries.findIndex((entry) =>
    entry.messageIndex === anchorMessage && entry.round === anchorRound);
  const checks: TurnEntry[] = [];
  for (let index = firstAnchor - 1; index >= 0; index--) {
    const entry = entries[index];
    if (entry.block.type === 'status' || entry.block.type === 'reasoning') continue;
    if (entry.internal) {
      if (entry.block.type === 'tool') checks.push(entry);
      continue;
    }
    if (!isVisibleText(entry) || checks.length === 0 || !verifiedChecks(checks)) return answer;
    // The earlier summary must be a text-only round; a tool round is work or a
    // correction, not a prior answer.
    const sameRound = entries.filter((candidate) =>
      candidate.messageIndex === entry.messageIndex && candidate.round === entry.round);
    if (sameRound.some((candidate) => candidate.block.type === 'tool')) return answer;
    for (const candidate of sameRound) {
      if (isVisibleText(candidate)) answer.add(candidate.block);
    }
    return answer;
  }
  return answer;
}

export function groupTurnBlocks(messages: ChatMessage[]): TurnGroups {
  const perMessage = messages.map(allBlocks);
  const answer = answerBlocks(messages, perMessage);
  const processBlocks: TurnBlockEntry[] = [];
  const answerItems: TurnBlockEntry[] = [];
  const answerTextParts: string[] = [];

  perMessage.forEach((blocks, index) => {
    for (const block of blocks) {
      if (!visible(block) || (block.type === 'text' && !block.content.trim())) continue;
      const entry = { block, messageId: messages[index].id };
      if (block.type === 'status' || answer.has(block)) {
        answerItems.push(entry);
        if (block.type === 'text') answerTextParts.push(block.content);
      } else {
        processBlocks.push(entry);
      }
    }
  });

  return { processBlocks, answerItems, answerTextParts };
}
