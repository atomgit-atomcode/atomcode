import test from 'node:test';
import assert from 'node:assert/strict';
import {
  createRoundTracker,
  lateReasoningFlags,
  reasoningRounds,
} from '../../src/chat/streamBuffer';

const event = (type: string, data: Record<string, unknown> = {}) => ({ type, data });

test('streaming and replay agree across a tool boundary', () => {
  const events = ['userMessage', 'reasoning', 'text', 'reasoning', 'toolResult', 'reasoning'].map(t => event(t));
  const track = createRoundTracker();
  const flags = events.map(e => track(e).late);
  assert.deepEqual(flags, [false, false, false, true, false, false]);
  assert.deepEqual(lateReasoningFlags(events), flags);
});

test('text-first and tool-only rounds keep their slots, even without reasoning', () => {
  const events = [
    event('reasoning', { content: 'first' }), event('toolStart'), event('toolResult'),
    event('toolStart'), event('toolResult'), event('text'),
  ];
  assert.deepEqual(reasoningRounds(events), [['first'], [], []]);
  events.push(event('reasoning', { content: 'late' }));
  assert.deepEqual(reasoningRounds(events), [['first'], [], ['late']]);
});

test('multiple results of a single batch do not create extra rounds', () => {
  const events = [
    event('toolBatchStart', { calls: [{ id: 'a' }, { id: 'b' }] }),
    event('toolStart', { id: 'a' }), event('toolResult', { id: 'a' }),
    event('toolStart', { id: 'b' }), event('toolProgress', { id: 'b' }), event('toolResult', { id: 'b' }),
    event('reasoning', { content: 'next' }), event('text'),
  ];
  assert.deepEqual(reasoningRounds(events), [[], ['next']]);
  assert.equal(lateReasoningFlags(events)[6], false);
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

test('a message taken into the turn starts its own rounds, as it does in the history', () => {
  const buffer = [
    event('userMessage', { text: 'hi' }),
    event('reasoning', { content: 'before' }),
    event('text', { content: 'answer0' }),
    event('steered', { id: 'queued-1', text: 'one more thing' }),
    event('reasoning', { content: 'after' }),
    event('text', { content: 'answer1' }),
  ];
  assert.deepEqual(lateReasoningFlags(buffer), buffer.map(() => false));
  assert.deepEqual(reasoningRounds(buffer), [['after']]);
});
