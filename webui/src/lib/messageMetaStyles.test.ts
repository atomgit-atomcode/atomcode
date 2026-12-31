import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const root = process.cwd();

test('assistant controls remain persistent and user controls retain their ordering', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');
  const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

  assert.match(chat, /msg-actions msg-actions-left[\s\S]*?\{copyBtn\}[\s\S]*?\{showTimestamp/);
  assert.match(chat, /class="msg-actions"[\s\S]*?msg-time msg-time-user[\s\S]*?\{copyBtn\}/);
  assert.doesNotMatch(css, /\.timeline-message:hover \.msg-actions/);
  assert.doesNotMatch(css, /(?:^|\n)\.msg-actions\s*\{[^}]*opacity:\s*0/s);
});

test('full dates remain available while user messages can show compact time', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');

  assert.match(chat, /d\.getFullYear\(\).*pad2\(d\.getMonth\(\) \+ 1\).*pad2\(d\.getDate\(\)\).*pad2\(d\.getHours\(\)\).*pad2\(d\.getMinutes\(\)\).*pad2\(d\.getSeconds\(\)\)/s);
  assert.doesNotMatch(chat, /function formatMsgTimeFull/);
});

test('live assistant timestamps are assigned at the terminal boundary', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');

  assert.doesNotMatch(chat, /role: 'assistant', parts: \[\], ts: now/);
  assert.match(chat, /function finishAssistantTurn\([\s\S]*?const ts = Date\.now\(\);[\s\S]*?stampLastAssistantCompletion\(ts, stopReason, session, recapKey, stats\?\.duration_ms\)/);
  assert.match(chat, /case 'done': \{[\s\S]*?finishAssistantTurn\(event\.session_id, event\.stop_reason,/);
  assert.match(chat, /if \(terminal\) \{[\s\S]*?finishAssistantTurn\(liveSessionIdRef\.current, e\.stop_reason,/);
});

test('jumping to the bottom preserves turn stats and sending resets them before either transport starts', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');
  const scroll = chat.match(/const scrollToBottom = [\s\S]*?\n  };/)?.[0];
  assert.ok(scroll);
  assert.doesNotMatch(scroll, /setTurnStats/);
  const deliver = chat.slice(chat.indexOf('async function deliver('));
  const beforeSend = deliver.slice(0, deliver.indexOf('if (sync)'));
  assert.match(beforeSend, /const startsNewTurn = !busyRef\.current/);
  assert.match(beforeSend, /if \(startsNewTurn\) \{[^}]*setTurnStats\(null\)/);
});
