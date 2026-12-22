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

export function filteredBlocks(message: ChatMessage): MessageBlock[] {
  const allBlocks = message.blocks && message.blocks.length > 0 ? message.blocks : blocksFromLegacyMessage(message);
  return allBlocks.filter((block) => block.type !== 'tool' || shouldRenderToolCall(block.tool));
}

function isProcessType(block: MessageBlock): boolean {
  return block.type === 'reasoning' || block.type === 'tool';
}

function hasNonEmptyText(blocks: MessageBlock[]): boolean {
  return blocks.some((block) => block.type === 'text' && block.content.trim().length > 0);
}

/** A message that carries tool calls together with text is narration, not a final answer. */
function carriesToolCall(message: ChatMessage): boolean {
  if ((message.toolCalls?.length ?? 0) > 0) return true;
  const allBlocks = message.blocks && message.blocks.length > 0 ? message.blocks : blocksFromLegacyMessage(message);
  return allBlocks.some((block) => block.type === 'tool');
}

/**
 * Split one completed turn's assistant blocks into folded process and visible
 * answer. Reasoning, tool calls, file artifacts and permission/question blocks
 * belong to the process fold; the final answer text and status notices (e.g.
 * a rate-limit/abort warning explaining why the turn ended) stay visible.
 *
 * The answer anchor is the last message that carries non-empty text: a model
 * can write its final answer and then run a few more actions, so requiring it
 * to live in the very last message would fold the answer away. When the harness
 * injects a continuation nudge (e.g. "verify your edits") after the model
 * already produced its summary, the model follows up with a short text-only
 * confirmation. Trailing text-only messages connected to the anchor only by
 * tool-only rounds therefore join the answer too, while the backward scan stops
 * at narration that couples text with tool calls. Empty text blocks never count
 * as an answer.
 */
export function groupTurnBlocks(messages: ChatMessage[]): TurnGroups {
  const perMessage = messages.map((message) => ({ message, blocks: filteredBlocks(message) }));

  let answerAnchor = -1;
  for (let index = perMessage.length - 1; index >= 0; index -= 1) {
    if (hasNonEmptyText(perMessage[index].blocks)) {
      answerAnchor = index;
      break;
    }
  }

  const answerMessageIndexes = new Set<number>();
  if (answerAnchor >= 0) {
    answerMessageIndexes.add(answerAnchor);
    for (let index = answerAnchor - 1; index >= 0; index -= 1) {
      const { message, blocks } = perMessage[index];
      if (!hasNonEmptyText(blocks)) continue;
      if (carriesToolCall(message)) break;
      answerMessageIndexes.add(index);
    }
  }

  const processBlocks: TurnBlockEntry[] = [];
  const answerItems: TurnBlockEntry[] = [];
  const answerTextParts: string[] = [];

  perMessage.forEach(({ message, blocks }, index) => {
    const ownsAnswerText = answerMessageIndexes.has(index);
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
      } else if (block.type === 'status') {
        // Status notices report how the turn ended (rate limit, abort, ...);
        // folding them would hide the failure reason from the user.
        answerItems.push({ block, messageId: message.id });
      } else {
        processBlocks.push({ block, messageId: message.id });
      }
    }
  });

  return { processBlocks, answerItems, answerTextParts };
}
