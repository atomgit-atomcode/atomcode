import { ChatMessage, MessageBlock } from '../state/types';
import { blocksFromLegacyMessage } from '../state/blocks';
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
// Scan past trailing actions, then keep the final text up to the previous
// tool boundary. Even a hidden todo call separates rounds.
function answerBlocks(messages: ChatMessage[], blocks: MessageBlock[][]): Set<MessageBlock> {
  const answer = new Set<MessageBlock>();
  for (let i = blocks.length - 1; i >= 0; i--) {
    for (let j = blocks[i].length - 1; j >= 0; j--) {
      const block = blocks[i][j];
      if (block.type === 'tool' && answer.size) break;
      if (block.type === 'text' && block.content.trim()) answer.add(block);
    }
    if (answer.size) {
      for (const block of verifiedSummary(messages, blocks, i)) answer.add(block);
      break;
    }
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
