import test from 'node:test';
import assert from 'node:assert/strict';
import { groupTurnBlocks } from '../src/components/turnGrouping';
import type { ChatMessage, ToolCallData } from '../src/state/types';

const tool = (id: string, name = 'read_file'): ToolCallData => ({
  id,
  name,
  args: '{}',
  status: 'done',
});

const assistant = (id: string, content: string, toolCalls: ToolCallData[] = []): ChatMessage => ({
  id,
  role: 'assistant',
  text: content,
  toolCalls,
  timestamp: 1,
});

test('final answer emitted before trailing tool actions stays visible', () => {
  const messages: ChatMessage[] = [
    assistant('m1', '我先检查相关文件。', [tool('t1')]),
    assistant('m2', '问题已经修复，改动在 foo.ts。', [tool('t2')]),
    assistant('m3', '<!-- progress -->', []),
  ];
  // The last message has only an empty/whitespace text area: the real answer
  // lives in the previous message and must not be folded into the process.
  messages[2].blocks = [{ id: 'b-last', type: 'text', content: '   ' }];

  const groups = groupTurnBlocks(messages);
  assert.deepEqual(groups.answerTextParts, ['问题已经修复，改动在 foo.ts。']);
  assert.deepEqual(groups.answerItems.map((item) => item.block.id), ['m2-text-0']);
  // Earlier narration and every tool call stay in the folded process.
  assert.deepEqual(
    groups.processBlocks.map((item) => item.block.id),
    ['m1-text-0', 'm1-tool-t1', 'm2-tool-t2'],
  );
});

test('normal turn keeps only the last message text as answer' , () => {
  const messages: ChatMessage[] = [
    assistant('m1', '正在读取文件。', [tool('t1')]),
    assistant('m2', '最终回答如下。', []),
  ];

  const groups = groupTurnBlocks(messages);
  assert.deepEqual(groups.answerTextParts, ['最终回答如下。']);
  assert.deepEqual(groups.answerItems.map((item) => item.block.id), ['m2-text-0']);
  assert.deepEqual(
    groups.processBlocks.map((item) => item.block.id),
    ['m1-text-0', 'm1-tool-t1'],
  );
});

test('empty trailing text blocks never pretend an answer exists', () => {
  const messages: ChatMessage[] = [
    assistant('m1', '正在处理。', [tool('t1'), tool('t2', 'todowrite')]),
  ];
  messages[0].blocks = [
    { id: 'b-text', type: 'text', content: '正在处理。' },
    { id: 'b-empty', type: 'text', content: '' },
    { id: 'b-tool', type: 'tool', tool: tool('t1') },
  ];

  const groups = groupTurnBlocks(messages);
  // Only the non-empty text (last message with real text) is the answer.
  assert.deepEqual(groups.answerTextParts, ['正在处理。']);
  assert.equal(groups.answerItems.some((item) => item.block.id === 'b-empty'), false);
  assert.deepEqual(groups.processBlocks.map((item) => item.block.id), ['b-tool']);
});

test('a turn with no text has no answer', () => {
  const messages: ChatMessage[] = [
    assistant('m1', '', [tool('t1')]),
    assistant('m2', '', [tool('t2')]),
  ];

  const groups = groupTurnBlocks(messages);
  assert.deepEqual(groups.answerItems, []);
  assert.deepEqual(groups.answerTextParts, []);
  assert.deepEqual(groups.processBlocks.map((item) => item.block.id), ['m1-tool-t1', 'm2-tool-t2']);
});
