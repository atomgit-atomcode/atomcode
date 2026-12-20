import { ChatMessage, MessageBlock } from '../state/types';
import { blocksFromLegacyMessage } from '../state/blocks';
import { shouldRenderToolCall } from '../state/todo';

export interface TurnBlockEntry {
  block: MessageBlock;
  messageId: string;
}

export interface TurnGroups {
  earlyVisible: TurnBlockEntry[];
  processBlocks: TurnBlockEntry[];
  answerItems: TurnBlockEntry[];
  answerTextParts: string[];
}

export function filteredBlocks(message: ChatMessage): MessageBlock[] {
  const allBlocks = message.blocks && message.blocks.length > 0 ? message.blocks : blocksFromLegacyMessage(message);
  return allBlocks.filter((block) => block.type !== 'tool' || shouldRenderToolCall(block.tool));
}

function isProcessType(block: MessageBlock): boolean {
  return block.type === 'reasoning' || block.type === 'tool';
}

/**
 * Split one completed turn's assistant blocks into folded process and visible
 * answer. The answer text is the last message that actually carries non-empty
 * text: a model can write its final answer and then run a few more actions, so
 * requiring it to live in the very last message would fold the answer away.
 * Empty text blocks never count as an answer.
 */
export function groupTurnBlocks(messages: ChatMessage[]): TurnGroups {
  const perMessage = messages.map((message) => ({ message, blocks: filteredBlocks(message) }));
  const lastIndex = perMessage.length - 1;

  let answerTextMessageIndex = -1;
  perMessage.forEach(({ blocks }, index) => {
    if (blocks.some((block) => block.type === 'text' && block.content.trim().length > 0)) {
      answerTextMessageIndex = index;
    }
  });

  const earlyVisible: TurnBlockEntry[] = [];
  const processBlocks: TurnBlockEntry[] = [];
  const answerItems: TurnBlockEntry[] = [];
  const answerTextParts: string[] = [];

  perMessage.forEach(({ message, blocks }, index) => {
    const isLast = index === lastIndex;
    const ownsAnswerText = index === answerTextMessageIndex;
    for (const block of blocks) {
      if (isProcessType(block)) {
        processBlocks.push({ block, messageId: message.id });
      } else if (block.type === 'text') {
        if (!block.content.trim()) continue;
        if (ownsAnswerText) {
          answerItems.push({ block, messageId: message.id });
          answerTextParts.push(block.content);
        } else {
          processBlocks.push({ block, messageId: message.id });
        }
      } else if (isLast) {
        answerItems.push({ block, messageId: message.id });
      } else {
        earlyVisible.push({ block, messageId: message.id });
      }
    }
  });

  return { earlyVisible, processBlocks, answerItems, answerTextParts };
}
