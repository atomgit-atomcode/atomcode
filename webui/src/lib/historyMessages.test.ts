import { displayImageMarkers } from './historyMessages.ts';
import test from 'node:test';
import assert from 'node:assert/strict';
import {
  assistantTurnEndFlags,
  isInternalHistoryUserMessage,
  isUserInterruptionMessage,
  sessionMessagesToMarkdownLines,
  shouldShowAssistantTimestamp,
} from './historyMessages.ts';
import type { SessionMessage } from '../api.ts';

test('isInternalHistoryUserMessage hides synthetic and legacy internal users', () => {
  assert.equal(isInternalHistoryUserMessage('real prompt'), false);
  assert.equal(isInternalHistoryUserMessage('real prompt', true), true);
  assert.equal(
    isInternalHistoryUserMessage('You made code edits but have not verified them. Run cargo check.'),
    true,
  );
  assert.equal(
    isInternalHistoryUserMessage('Output limit hit when running pytest; how do I debug it?'),
    false,
  );
});

test('sessionMessagesToMarkdownLines skips internal user messages', () => {
  const messages: SessionMessage[] = [
    { role: 'user', content: 'real prompt' },
    { role: 'user', content: 'You made code edits but have not verified them.', synthetic: true },
    { role: 'user', content: '[Auto-read from error: src/main.rs]\nfn main() {}' },
    { role: 'assistant', content: 'reply' },
  ];

  const markdown = sessionMessagesToMarkdownLines(messages, 'Session').join('\n');

  assert.match(markdown, /## User\n\nreal prompt/);
  assert.match(markdown, /## Assistant\n\nreply/);
  assert.doesNotMatch(markdown, /not verified/);
  assert.doesNotMatch(markdown, /Auto-read/);
});

test('isUserInterruptionMessage recognizes provenance and legacy snapshots', () => {
  assert.equal(isUserInterruptionMessage({
    role: 'user',
    content: 'hidden boundary',
    synthetic: true,
    internal_origin: 'atomcode.user_interruption',
  }), true);
  assert.equal(isUserInterruptionMessage({
    role: 'user',
    content: '[The previous response was interrupted by the user before completing. Reconsider.]',
    synthetic: true,
  }), true);
  assert.equal(isUserInterruptionMessage({
    role: 'user',
    content: 'I interrupted the task myself',
  }), false);
});

test('assistant timestamps render only once at the end of a turn', () => {
  assert.equal(shouldShowAssistantTimestamp(false, false, 'intermediate tool note', false), false);
  assert.equal(shouldShowAssistantTimestamp(true, false, 'final reply', false), true);
  assert.equal(shouldShowAssistantTimestamp(true, true, 'streaming reply', false), false);
  assert.equal(shouldShowAssistantTimestamp(true, false, '', false), false);
  assert.equal(shouldShowAssistantTimestamp(true, false, 'failed reply', true), false);
});

test('assistant turn boundaries ignore intermediate rounds and system notices', () => {
  assert.deepEqual(
    assistantTurnEndFlags([
      'user',
      'assistant',
      'assistant',
      'system',
      'user',
      'assistant',
      'system',
    ].map(role => ({ role }))),
    [false, false, true, false, false, true, false],
  );
  assert.deepEqual(
    assistantTurnEndFlags([{ role: 'user' }, { role: 'assistant', ts: 1 }, { role: 'assistant' }]),
    [false, true, true],
    'a turn that started by itself',
  );
  assert.deepEqual(
    assistantTurnEndFlags([{ role: 'user', turnId: 1 }, { role: 'assistant' }, { role: 'user', turnId: 1 }, { role: 'assistant' }, { role: 'user', turnId: 2 }]),
    [false, false, false, true, false],
    'a message sent into a running turn',
  );
});

test('sessionMessagesToMarkdownLines skips verify cadence assistant messages', () => {
  const messages: SessionMessage[] = [
    { role: 'user', content: 'create f.txt' },
    { role: 'assistant', content: 'No verification is needed.', internal_origin: 'verify_cadence' },
    { role: 'assistant', content: 'I am AtomCode.' },
  ];

  const markdown = sessionMessagesToMarkdownLines(messages, 'Session').join('\n');

  assert.doesNotMatch(markdown, /No verification is needed/);
  assert.match(markdown, /I am AtomCode/);
});

test('sessionMessagesToMarkdownLines skips camel case verify cadence assistant messages', () => {
  const messages: SessionMessage[] = [
    { role: 'assistant', content: 'No verification is needed.', internalOrigin: 'verify_cadence' },
    { role: 'assistant', content: 'I am AtomCode.' },
  ];

  const markdown = sessionMessagesToMarkdownLines(messages, 'Session').join('\n');

  assert.doesNotMatch(markdown, /No verification is needed/);
  assert.match(markdown, /I am AtomCode/);
});

test('sessionMessagesToMarkdownLines keeps verify cadence assistants with tool calls', () => {
  const messages: SessionMessage[] = [
    {
      role: 'assistant',
      content: 'Running verification',
      internal_origin: 'verify_cadence',
      tool_calls: [{ id: 'b1', name: 'bash', arguments: '{"command":"true"}' }],
    },
  ];

  const markdown = sessionMessagesToMarkdownLines(messages, 'Session').join('\n');

  assert.match(markdown, /Running verification/);
  assert.match(markdown, /### Tool: bash/);
});

 test('retained user provenance does not hide the original human message', async () => {
  const { isRetainedHistoryUserMessage } = await import('./historyMessages.ts');
  const historical = { role: 'user', content: 'original task', synthetic: false, internal_origin: 'compaction_retained_user' };
  assert.equal(isRetainedHistoryUserMessage(historical), true);
  assert.equal(isInternalHistoryUserMessage(historical.content, historical.synthetic), false);
  assert.equal(isRetainedHistoryUserMessage({ ...historical, internal_origin: undefined }), false);
  assert.equal(isRetainedHistoryUserMessage({ ...historical, role: 'assistant' }), false);
 });


test('visible thumbnails replace trailing image markers without removing inline references', () => {
  const images = [{ media_type: 'image/png', data: 'eA==' }, { media_type: 'image/png', data: 'eQ==' }];
  assert.equal(displayImageMarkers('compare these [Image #1] [Image #2]', images), 'compare these');
  assert.equal(displayImageMarkers('[Image #1] differs from [Image #2].', images), '[Image #1] differs from [Image #2].');
  assert.equal(displayImageMarkers('look [Image #1]'), 'look [Image #1]');
  assert.equal(displayImageMarkers('look [Image #1] [Image #2]', images.slice(0, 1)), 'look [Image #1] [Image #2]');
  assert.equal(displayImageMarkers('[Image #1]', [{ media_type: 'image/png', data: '', missing: true }]), '[Image #1]');
  assert.equal(displayImageMarkers('[Image #1]', [{ media_type: 'image/png', data: '', missing: true }, images[1]]), '[Image #1]');
});
