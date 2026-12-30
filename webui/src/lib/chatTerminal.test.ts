import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  activeTurnSubmissionDisposition,
  chatRecoveryPolicy,
  classifyChatDone,
  createLiveLifecycleState,
  incompleteReason,
  isCurrentChatStream,
  liveDetachDisposition,
  liveSessionSwitchDisposition,
  liveSnapshotQueueDisposition,
  reduceChatRecovery,
  reduceLiveLifecycle,
  resolveUserInputRequest,
  completeUserInputRequest,
  retainContinuedUserInput,
  restoreLiveSnapshot,
  sessionHeldElsewhere,
  syncAttachDisposition,
} from './chatTerminal.ts';

test('active turn submissions queue in both live runtimes and legacy chat turns', () => {
  assert.equal(activeTurnSubmissionDisposition(false, false), 'send');
  assert.equal(activeTurnSubmissionDisposition(false, true), 'send');
  assert.equal(activeTurnSubmissionDisposition(true, false), 'queue');
  assert.equal(activeTurnSubmissionDisposition(true, true), 'live-queue');
});

test('active turns accept input before transient mode and compaction gates', () => {
  assert.equal(activeTurnSubmissionDisposition(true, false, true, false), 'queue');
  assert.equal(activeTurnSubmissionDisposition(true, false, false, true), 'queue');
  assert.equal(activeTurnSubmissionDisposition(true, true, true, true), 'live-queue');
  assert.equal(activeTurnSubmissionDisposition(false, false, true, false), 'blocked');
  assert.equal(activeTurnSubmissionDisposition(false, false, false, true), 'blocked');
});

test('legacy done and stopped are natural completions that preserve queued messages', () => {
  assert.deepEqual(classifyChatDone({}), {
    kind: 'completed',
    discardQueued: false,
  });
  assert.deepEqual(classifyChatDone({ stopReason: 'stopped' }), {
    kind: 'completed',
    discardQueued: false,
  });
});

test('budget and loop-guard terminals are incomplete and discard queued messages', () => {
  assert.deepEqual(
    classifyChatDone({
      stopReason: 'max_rounds',
      message: 'Turn reached its round budget',
    }),
    {
      kind: 'incomplete',
      discardQueued: true,
      detail: 'Turn reached its round budget',
    },
  );

  for (const stopReason of ['max_continuations', 'repeat_loop', 'tool_loop_detected']) {
    assert.deepEqual(classifyChatDone({ stopReason }), {
      kind: 'incomplete',
      discardQueued: true,
      detail: stopReason,
    });
  }
});

test('unknown explicit stop reasons fail closed instead of being reported as success', () => {
  assert.deepEqual(classifyChatDone({ stopReason: 'future_terminal' }), {
    kind: 'incomplete',
    discardQueued: true,
    detail: 'future_terminal',
  });
});

test('live errors are diagnostic until one authoritative idle state consumes the terminal', () => {
  let state = createLiveLifecycleState();
  ({ state } = reduceLiveLifecycle(state, { type: 'state', running: true }));

  const diagnostic = reduceLiveLifecycle(state, {
    type: 'error',
    message: 'provider stream failed',
  });
  state = diagnostic.state;
  assert.equal(state.running, true);
  assert.equal(diagnostic.diagnostic, 'provider stream failed');
  assert.equal(diagnostic.terminal, undefined);

  const terminal = reduceLiveLifecycle(state, {
    type: 'state',
    running: false,
    stopReason: 'tool_loop_detected',
  });
  state = terminal.state;
  assert.equal(state.running, false);
  assert.deepEqual(terminal.terminal, {
    kind: 'incomplete',
    discardQueued: true,
    detail: 'tool_loop_detected',
  });

  const duplicate = reduceLiveLifecycle(state, {
    type: 'state',
    running: false,
    stopReason: 'tool_loop_detected',
  });
  assert.equal(duplicate.terminal, undefined);
});

test('live snapshot never infers running from a trailing user message', () => {
  const restored = restoreLiveSnapshot([{ role: 'user', text: 'persisted but idle' }]);
  assert.deepEqual(restored, {
    messages: [{ role: 'user', text: 'persisted but idle' }],
    running: false,
  });
});

test('live replay input and running state restore an active turn after an idle snapshot', () => {
  let state = createLiveLifecycleState();
  ({ state } = reduceLiveLifecycle(state, { type: 'snapshot' }));
  assert.equal(state.running, false);

  ({ state } = reduceLiveLifecycle(state, { type: 'input_accepted' }));
  assert.equal(state.running, true);

  ({ state } = reduceLiveLifecycle(state, { type: 'state', running: true }));
  assert.equal(state.running, true);
});

test('an active live turn cannot be detached locally without a recoverable protocol', () => {
  assert.deepEqual(liveDetachDisposition(true), {
    allowed: false,
    reason: 'active_turn',
  });
  assert.deepEqual(liveDetachDisposition(false), { allowed: true });
});

test('an active live turn keeps ownership of its foreground session', () => {
  assert.deepEqual(liveSessionSwitchDisposition(true), {
    allowed: false,
    reason: 'active_turn',
  });
  assert.deepEqual(liveSessionSwitchDisposition(false), { allowed: true });
});

test('reconnect snapshot discards an unresolved queue when terminal replay is unavailable', () => {
  assert.deepEqual(liveSnapshotQueueDisposition(true, 2), {
    discardQueued: true,
    reason: 'terminal_unknown',
  });
  assert.deepEqual(liveSnapshotQueueDisposition(false, 2), {
    discardQueued: false,
  });
  assert.deepEqual(liveSnapshotQueueDisposition(true, 0), {
    discardQueued: false,
  });
});

test('detached and unknown chat recovery states block sends and queue draining', () => {
  let state = reduceChatRecovery('ready', {
    type: 'session_switch',
    hasSession: true,
  });
  assert.equal(state, 'checking');
  assert.deepEqual(chatRecoveryPolicy(state), {
    allowSend: false,
    allowQueueDrain: false,
    allowStop: true,
  });

  state = reduceChatRecovery(state, { type: 'active_check_failed' });
  assert.equal(state, 'discovery_failed');
  assert.equal(chatRecoveryPolicy(state).allowQueueDrain, false);
  assert.equal(reduceChatRecovery(state, { type: 'active_check_succeeded', active: false }), 'ready');
  assert.equal(chatRecoveryPolicy(state).allowSend, false);

  state = reduceChatRecovery(state, { type: 'stop_failed' });
  assert.equal(state, 'terminal_unknown');
  state = reduceChatRecovery(state, { type: 'stop_succeeded' });
  assert.equal(state, 'ready');
});

test('detached active chat unlocks only after stop success or an authoritative terminal', () => {
  let state = reduceChatRecovery('checking', {
    type: 'active_check_succeeded',
    active: true,
  });
  assert.equal(state, 'detached_active');
  assert.equal(chatRecoveryPolicy(state).allowSend, false);
  assert.equal(chatRecoveryPolicy(state).allowQueueDrain, false);

  state = reduceChatRecovery(state, { type: 'authoritative_terminal' });
  assert.equal(state, 'ready');
  assert.deepEqual(chatRecoveryPolicy(state), {
    allowSend: true,
    allowQueueDrain: true,
    allowStop: false,
  });
});

test('sync cannot replace an active or unresolved non-sync transport', () => {
  assert.deepEqual(syncAttachDisposition(true, 'ready'), {
    allowed: false,
    reason: 'active_chat',
  });
  assert.deepEqual(syncAttachDisposition(false, 'terminal_unknown'), {
    allowed: false,
    reason: 'unresolved_chat',
  });
  assert.deepEqual(syncAttachDisposition(false, 'ready'), { allowed: true });
});

test('late chat events are rejected by request and session generation', () => {
  assert.equal(isCurrentChatStream('request-a', 3, 'request-a', 3, false), true);
  assert.equal(isCurrentChatStream('request-a', 3, 'request-b', 3, false), false);
  assert.equal(isCurrentChatStream('request-a', 3, 'request-a', 4, false), false);
  assert.equal(isCurrentChatStream('request-a', 3, 'request-a', 3, true), false);
});

test('a live user-input terminal clears only its matching prompt', () => {
  const current = { request_id: 42, question: 'Pick one' };
  assert.equal(resolveUserInputRequest(current, 42), null);
  assert.equal(resolveUserInputRequest(current, 41), current);
  assert.equal(resolveUserInputRequest(null, 42), null);
});

test('a session another atomcode holds is told apart from other failures', () => {
  assert.equal(
    sessionHeldElsewhere('session "3f5a" is already in use by another runtime'),
    true,
  );
  assert.equal(sessionHeldElsewhere('会话 3f5a 已被另一个运行环境使用'), true);
  assert.equal(sessionHeldElsewhere('会话 3f5a 已在另一个窗口或编辑器中打开，请先在那边关闭它'), true);
  assert.equal(sessionHeldElsewhere('HTTP 500'), false);
  assert.equal(sessionHeldElsewhere(undefined), false);
});

test('late HTTP completion preserves replacement prompts even when native ids repeat', () => {
  const submitted = { request_id: 42 };
  const replacement = { request_id: 42 };
  const next = { request_id: 43 };
  assert.equal(completeUserInputRequest(submitted, submitted), null);
  assert.equal(completeUserInputRequest(replacement, submitted), replacement);
  assert.equal(completeUserInputRequest(next, submitted), next);
  assert.equal(completeUserInputRequest(null, submitted), null);
});

test('only a continued live question survives normal idle', () => {
  const pending = { request_id: 900, goal_question_pending: true, response_transport: 'live' };
  assert.equal(retainContinuedUserInput(pending, true), pending);
  assert.equal(retainContinuedUserInput(pending, false), null);
  assert.equal(retainContinuedUserInput({ ...pending, goal_question_pending: false }, true), null);
  assert.equal(retainContinuedUserInput({ ...pending, response_transport: 'chat' }, true), null);
  assert.equal(retainContinuedUserInput(null, true), null);
});

test('an unfinished turn is told in words, and once', () => {
  // The service sent a sentence: it is the reason.
  assert.deepEqual(incompleteReason('max_rounds', 'Budget reached', false), { text: 'Budget reached' });
  assert.deepEqual(incompleteReason('max_rounds', 'max_rounds', false), { key: 'stop.maxRounds' });
  assert.deepEqual(incompleteReason('future_reason', 'future_reason', false), { key: 'stop.unknown' });
  // The error that ended the turn is already on the page.
  assert.equal(incompleteReason('provider_error', 'provider_error', true), undefined);
  assert.deepEqual(incompleteReason('provider_error', 'provider_error', false), { key: 'stop.model' });
  // An earlier error does not explain a turn that ran out of steps.
  assert.deepEqual(incompleteReason('max_rounds', 'max_rounds', true), { key: 'stop.maxRounds' });
});
