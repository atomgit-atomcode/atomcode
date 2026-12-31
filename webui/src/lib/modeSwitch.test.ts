import { test } from 'node:test';
import assert from 'node:assert';
import {
  ModeRequests,
  beginModeSwitch,
  completeModeSwitch,
  failModeSwitch,
  initModeState,
  modeForQueuedPrompt,
  type ApprovalMode,
} from './modeSwitch.ts';

test('beginning a mode switch separates confirmed and display mode', () => {
  assert.deepEqual(beginModeSwitch(initModeState('build'), 'plan'), {
    confirmedMode: 'build' satisfies ApprovalMode,
    displayMode: 'plan' satisfies ApprovalMode,
    pendingMode: 'plan' satisfies ApprovalMode,
  });
});

test('successful mode switch promotes daemon-confirmed mode', () => {
  const pending = beginModeSwitch(initModeState('build'), 'plan');

  assert.deepEqual(completeModeSwitch(pending, 'plan'), {
    confirmedMode: 'plan' satisfies ApprovalMode,
    displayMode: 'plan' satisfies ApprovalMode,
  });
});

test('successful mode switch uses the daemon-confirmed mode even when it differs from the request', () => {
  const pending = beginModeSwitch(initModeState('build'), 'plan');

  assert.deepEqual(completeModeSwitch(pending, 'build'), {
    confirmedMode: 'build' satisfies ApprovalMode,
    displayMode: 'build' satisfies ApprovalMode,
  });
});

test('failed mode switch rolls display back to confirmed mode', () => {
  const pending = beginModeSwitch(initModeState('build'), 'bypass');

  assert.deepEqual(failModeSwitch(pending), {
    confirmedMode: 'build' satisfies ApprovalMode,
    displayMode: 'build' satisfies ApprovalMode,
  });
});

test('pending mode switch ignores a second user selection', () => {
  const pending = beginModeSwitch(initModeState('build'), 'plan');

  assert.deepEqual(beginModeSwitch(pending, 'bypass'), pending);
});

test('mode switch supports accept_edits', () => {
  const pending = beginModeSwitch(initModeState('build'), 'accept_edits');
  assert.deepEqual(pending, {
    confirmedMode: 'build' satisfies ApprovalMode,
    displayMode: 'accept_edits' satisfies ApprovalMode,
    pendingMode: 'accept_edits' satisfies ApprovalMode,
  });
  assert.deepEqual(completeModeSwitch(pending, 'accept_edits'), {
    confirmedMode: 'accept_edits' satisfies ApprovalMode,
    displayMode: 'accept_edits' satisfies ApprovalMode,
  });
});

test('queued prompts defer mode binding while a switch is pending', () => {
  assert.equal(modeForQueuedPrompt(initModeState('build')), 'build');
  assert.equal(
    modeForQueuedPrompt(beginModeSwitch(initModeState('build'), 'bypass')),
    undefined,
  );
});

test('a detached preflight cannot post to a new page, even after A -> B -> A', async () => {
  const requests = new ModeRequests();
  const effort = Promise.withResolvers<string | null>();
  let posts = 0;
  let session = 'A';
  const first = requests.change(() => session === 'A', () => effort.promise, async () => {
    posts++;
    return {mode: 'bypass' as const};
  }, assert.fail, assert.fail);
  session = 'B';
  requests.invalidate();
  session = 'A';
  requests.invalidate();
  effort.resolve('low');
  await first;
  assert.equal(posts, 0);
});

test('a new view ignores late switch success, failure and startup reads', async () => {
  for (const fail of [true, false]) {
    const requests = new ModeRequests();
    const receipt = Promise.withResolvers<{mode: ApprovalMode}>();
    const posted = Promise.withResolvers<void>();
    let state = beginModeSwitch(initModeState('build'), 'bypass');
    const first = requests.change(() => true, async () => null, () => {
      posted.resolve();
      return receipt.promise;
    }, result => { state = completeModeSwitch(state, result.mode); }, () => { state = failModeSwitch(state); });
    await posted.promise;
    requests.invalidate();
    state = initModeState('plan');
    assert.equal(modeForQueuedPrompt(state), 'plan');
    const startup = Promise.withResolvers<ApprovalMode>();
    const lateRead = requests.load(() => startup.promise, mode => { state = initModeState(mode); });
    state = beginModeSwitch(state, 'build');
    if (fail) receipt.reject(new Error('old failure'));
    else receipt.resolve({mode: 'bypass'});
    await first;
    assert.equal(state.pendingMode, 'build');
    await requests.change(() => true, async () => 'low', async effort => {
      assert.equal(effort, 'low');
      return {mode: 'accept_edits' as const};
    }, result => { state = completeModeSwitch(state, result.mode); }, assert.fail);
    startup.resolve('bypass');
    await lateRead;
    assert.deepEqual(state, initModeState('accept_edits'));
  }
});

test('a current preflight or POST failure unlocks the original confirmed mode', async () => {
  for (const preflight of [true, false]) {
    const requests = new ModeRequests();
    let state = beginModeSwitch(initModeState('plan'), 'bypass');
    await requests.change(() => true, async () => {
      if (preflight) throw new Error('preflight');
      return null;
    }, async () => { throw new Error('post'); }, assert.fail, error => {
      assert.equal(String(error), preflight ? 'Error: preflight' : 'Error: post');
      state = failModeSwitch(state);
    });
    assert.equal(modeForQueuedPrompt(state), 'plan');
  }
});
