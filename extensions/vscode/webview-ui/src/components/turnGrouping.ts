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

// Keep one prior summary only across explicitly verified rounds. A normal
// tool run, a failed check or an adjacent reply may instead be a correction.
function verifiedSummary(messages: ChatMessage[], blocks: MessageBlock[][], anchor: number) {
  if (blocks[anchor].some(block => block.type === 'tool')) return [];
  let prior = anchor - 1;
  while (messages[prior]?.verificationRound) {
    const checks = blocks[prior].filter(block => block.type === 'tool');
    if (!checks.length || checks.some(({ tool }) =>
      tool.status !== 'done' || !tool.success || tool.output === undefined)) return [];
    prior--;
  }
  if (prior < 0 || prior === anchor - 1 || blocks[prior].some(block => block.type === 'tool')) return [];
  return blocks[prior].filter(block => block.type === 'text' && block.content.trim());
}

// Live messages span tool rounds, while history has one message per round.
// The final answer is the last round (within the last message that carries
// text) holding a non-empty text block. Round membership comes from explicit
// block.round when streaming set it, otherwise from tool boundaries; either
// way a reasoning block cannot move an answer into the process fold.
function answerBlocks(messages: ChatMessage[], blocks: MessageBlock[][]): Set<MessageBlock> {
  const answer = new Set<MessageBlock>();
  for (let i = blocks.length - 1; i >= 0; i--) {
    const messageBlocks = blocks[i];
    if (!messageBlocks.length) continue;
    const rounds = blockRounds(messageBlocks);
    let lastTextRound = -1;
    for (let j = 0; j < messageBlocks.length; j++) {
      const block = messageBlocks[j];
      if (block.type === 'text' && block.content.trim()) lastTextRound = rounds[j];
    }
    if (lastTextRound < 0) continue;
    for (let j = 0; j < messageBlocks.length; j++) {
      const block = messageBlocks[j];
      if (rounds[j] !== lastTextRound) continue;
      if (block.type === 'text' && block.content.trim()) answer.add(block);
    }
    for (const block of verifiedSummary(messages, blocks, i)) answer.add(block);
    break;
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
