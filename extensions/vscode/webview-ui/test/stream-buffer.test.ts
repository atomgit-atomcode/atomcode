import test from 'node:test';
import assert from 'node:assert/strict';
import {
  appendReasoningEvent,
  currentRoundStart,
  lateReasoningFlags,
  reasoningRounds,
} from '../../src/chat/streamBuffer';

const event = (type: string, data: Record<string, unknown> = {}) => ({ type, data });

test('normal reasoning appends at the tail and is not late', () => {
  const buffer = [
    event('userMessage', { text: 'hi' }),
    event('toolResult', { id: 't0' }),
  ];
  const placed = appendReasoningEvent(buffer, (content) => event('reasoning', { content }), '思考');
  assert.equal(placed.late, false);
  assert.deepEqual(placed.buffer[placed.buffer.length - 1], event('reasoning', { content: '思考' }));
});

test('reasoning after visible output in the same round is flagged late', () => {
  const buffer = [
    event('userMessage', { text: 'hi' }),
    event('reasoning', { content: '先想' }),
    event('text', { content: '最终回答' }),
  ];
  const placed = appendReasoningEvent(buffer, (content) => event('reasoning', { content }), '迟到');
  assert.equal(placed.late, true);
  assert.equal(placed.buffer.length, buffer.length + 1);

  // After a tool result the round resets, so next-round reasoning is normal.
  const nextRound = appendReasoningEvent(
    [...placed.buffer, event('toolResult', { id: 't1' })],
    (content) => event('reasoning', { content }),
    '下一轮思考',
  );
  assert.equal(nextRound.late, false);
  assert.equal(currentRoundStart(nextRound.buffer), nextRound.buffer.length - 1);
});

test('reasoning rounds keep late reasoning with the round that produced it', () => {
  const buffer = [
    event('userMessage', { text: 'hi' }),
    event('reasoning', { content: 'r0' }),
    event('text', { content: 'answer0' }),
    event('toolResult', { id: 't0' }),
    event('reasoning', { content: 'r1' }),
    event('text', { content: 'answer1' }),
    event('reasoning', { content: 'late1' }),
  ];
  assert.deepEqual(reasoningRounds(buffer), [['r0'], ['r1', 'late1']]);
  const flags = lateReasoningFlags(buffer);
  assert.deepEqual(flags, [false, false, false, false, false, false, true]);
});

test('late reasoning flags reset across tool-result round boundaries', () => {
  const buffer = [
    event('userMessage', { text: 'hi' }),
    event('text', { content: 'done' }),
    event('reasoning', { content: 'late0' }),
    event('toolResult', { id: 't0' }),
    event('reasoning', { content: 'next-round' }),
    event('text', { content: 'answer1' }),
  ];
  assert.deepEqual(lateReasoningFlags(buffer), [false, false, true, false, false, false]);
});
