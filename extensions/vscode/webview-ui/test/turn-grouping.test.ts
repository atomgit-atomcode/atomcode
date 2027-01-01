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

test('file artifacts stay inside the process fold instead of leaking outside', () => {
  const messages: ChatMessage[] = [
    assistant('m1', '', []),
    assistant('m2', '所有改动已完成。', []),
  ];
  messages[0].blocks = [
    { id: 'm1-tool', type: 'tool', tool: tool('t1', 'write_file') },
    {
      id: 'm1-artifact',
      type: 'artifact',
      artifact: {
        id: 'file-1',
        artifactType: 'html',
        title: 'Minesweeper.html',
        language: 'html',
        content: '',
        status: 'complete',
      },
    },
  ];

  const groups = groupTurnBlocks(messages);
  assert.deepEqual(groups.answerTextParts, ['所有改动已完成。']);
  assert.deepEqual(groups.answerItems.map((item) => item.block.id), ['m2-text-0']);
  // Tool calls and file-modification artifacts belong to the folded process,
  // never to the visible answer area.
  assert.deepEqual(groups.processBlocks.map((item) => item.block.id), ['m1-tool', 'm1-artifact']);
});

test('status notices stay visible outside the process fold', () => {
  const messages: ChatMessage[] = [
    assistant('m1', '', [tool('t1', 'bash')]),
    assistant('m2', '部分结果已保留，请在新回合继续。', []),
  ];
  messages[1].blocks = [
    {
      id: 'm2-text',
      type: 'text',
      content: '部分结果已保留，请在新回合继续。',
    },
    {
      id: 'm2-status',
      type: 'status',
      status: {
        kind: 'warning',
        message: 'Turn incomplete (rate_limited). Partial results were preserved; continue in a new turn.',
      },
    },
  ];

  const groups = groupTurnBlocks(messages);
  assert.deepEqual(groups.answerItems.map((item) => item.block.id), ['m2-text', 'm2-status']);
  assert.deepEqual(groups.answerTextParts, ['部分结果已保留，请在新回合继续。']);
  assert.deepEqual(groups.processBlocks.map((item) => item.block.id), ['m1-tool-t1']);
});

test('summary split from its confirmation by a verification round stays visible', () => {
  const messages: ChatMessage[] = [
    assistant('m1', '开始检查相关文件。', [tool('t1', 'write_file')]),
    assistant('m2', '阶段进展：继续实现下一个游戏。', []),
    assistant('m3', '继续实现后续功能。', [tool('t2', 'write_file')]),
    assistant('m4', '最终总结：9 款新游戏全部完成并通过验收。', []),
    { ...assistant('m5', '', [{ ...tool('t3', 'bash'), success: true, output: 'ok' }]), verificationRound: true },
    assistant('m6', '快速检查已通过，无需额外处理。', []),
  ];

  const groups = groupTurnBlocks(messages);
  // The earlier summary and the trailing text-only confirmation are both the
  // answer; the tool-only verification round between them does not hide it.
  assert.deepEqual(groups.answerTextParts, [
    '最终总结：9 款新游戏全部完成并通过验收。',
    '快速检查已通过，无需额外处理。',
  ]);
  assert.deepEqual(groups.answerItems.map((item) => item.block.id), ['m4-text-0', 'm6-text-0']);
  // Mid-turn text-only progress notes and narration tied to tool calls remain
  // folded in the process.
  assert.deepEqual(groups.processBlocks.map((item) => item.block.id), [
    'm1-text-0',
    'm1-tool-t1',
    'm2-text-0',
    'm3-text-0',
    'm3-tool-t2',
    'm5-tool-t3',
  ]);
});

test('hidden todo actions still separate progress from the live answer', () => {
  const message = assistant('live', '');
  message.blocks = [
    { id: 'progress', type: 'text', content: '更新任务列表' },
    { id: 'plan', type: 'tool', tool: { ...tool('t', 'todowrite'), args: '{"todos":[]}' } },
    { id: 'answer', type: 'text', content: '已完成' },
    { id: 'last', type: 'tool', tool: tool('last') },
  ];
  const grouped = groupTurnBlocks([message]);
  assert.deepEqual(grouped.answerTextParts, ['已完成']);
  assert.deepEqual(grouped.processBlocks.map(item => item.block.id), ['progress', 'last']);
});

test('late reasoning with an explicit round never folds the final answer', () => {
  const message = assistant('live', '');
  // Same shape as a legacy live stream where late reasoning landed at the
  // tail after the answer, but every block carries its real round.
  message.blocks = [
    { id: 'r0', round: 0, type: 'reasoning', content: '先查文件' },
    { id: 't0', round: 0, type: 'text', content: '过程说明' },
    { id: 'tool0', round: 0, type: 'tool', tool: tool('t0') },
    { id: 'r1', round: 1, type: 'reasoning', content: '再确认' },
    { id: 't1', round: 1, type: 'text', content: '最终答案' },
    { id: 'late', round: 1, type: 'reasoning', content: '迟到推理' },
  ];
  const grouped = groupTurnBlocks([message]);
  assert.deepEqual(grouped.answerTextParts, ['最终答案']);
  assert.deepEqual(grouped.answerItems.map(item => item.block.id), ['t1']);
  assert.deepEqual(
    grouped.processBlocks.map(item => item.block.id),
    ['r0', 't0', 'tool0', 'r1', 'late'],
  );
});

test('derived rounds still choose the last text round when blocks lack round ids', () => {
  const message = assistant('live', '');
  message.blocks = [
    { id: 'r0', type: 'reasoning', content: '先查' },
    { id: 't0', type: 'text', content: '过程说明' },
    { id: 'tool0', type: 'tool', tool: tool('t0') },
    { id: 'r1', type: 'reasoning', content: '再确认' },
    { id: 't1', type: 'text', content: '最终答案' },
  ];
  const grouped = groupTurnBlocks([message]);
  assert.deepEqual(grouped.answerTextParts, ['最终答案']);
  assert.deepEqual(grouped.processBlocks.map(item => item.block.id), ['r0', 't0', 'tool0', 'r1']);
});

test('runtime internal block markers keep the summary before a passed check', () => {
  const message = assistant('live', '');
  message.blocks = [
    { id: 't0', round: 0, type: 'text', content: '总结：已提交。' },
    { id: 'r1', round: 1, internalOrigin: 'verify_cadence', type: 'reasoning', content: '验证' },
    { id: 'tool1', round: 1, internalOrigin: 'verify_cadence', type: 'tool',
      tool: { ...tool('v1', 'bash'), success: true, output: 'ok' } },
    { id: 't2', round: 2, type: 'text', content: '验证通过。' },
  ];
  const grouped = groupTurnBlocks([message]);
  assert.deepEqual(grouped.answerTextParts, ['总结：已提交。', '验证通过。']);
  assert.deepEqual(grouped.processBlocks.map(item => item.block.id), ['r1', 'tool1']);
});

test('runtime internal markers do not rescue a summary after a failed check', () => {
  const message = assistant('live', '');
  message.blocks = [
    { id: 't0', round: 0, type: 'text', content: '总结：已提交。' },
    { id: 'tool1', round: 1, internalOrigin: 'verify_cadence', type: 'tool',
      tool: { ...tool('v1', 'bash'), success: false, output: 'exit 1' } },
    { id: 't2', round: 2, type: 'text', content: '更正，验证失败。' },
  ];
  const grouped = groupTurnBlocks([message]);
  assert.deepEqual(grouped.answerTextParts, ['更正，验证失败。']);
});
