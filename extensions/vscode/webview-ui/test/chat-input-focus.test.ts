import assert from 'node:assert/strict';
import test from 'node:test';
import { mountChatInputFocus } from '../src/utils/chatInputFocus';

function setup(userAgent = 'Windows') {
  const body = {};
  const doc = { body, activeElement: body };
  let calls = 0;
  const input = { focus() { calls++; doc.activeElement = input; } };
  doc.activeElement = input;
  const listeners = new Map<string, Function>();
  const reports: unknown[] = [];
  const win = {
    document: doc,
    navigator: { userAgent },
    addEventListener(name: string, fn: Function) { listeners.set(name, fn); },
    removeEventListener(name: string, fn: Function) {
      if (listeners.get(name) === fn) listeners.delete(name);
    },
  };
  const dispose = mountChatInputFocus(win as unknown as Window,
    { current: input as HTMLTextAreaElement }, msg => reports.push(msg));
  function emit(name: string, key = 'Alt', altGraph = false) {
    let prevented = false;
    listeners.get(name)?.({
      key, target: doc.activeElement, getModifierState: () => altGraph,
      preventDefault() { prevented = true; },
    });
    return prevented;
  }
  return { emit, input, doc, reports, dispose, calls: () => calls };
}

test('Alt+Tab restores immediately and still consumes the late Alt keyup', () => {
  const { emit, doc, input, reports } = setup();
  assert.ok(emit('keydown'));
  emit('keydown', 'Tab');
  emit('blur');
  assert.deepEqual(reports, [{ type: 'chatInputFocusState', windowsClient: true, focused: true, altHeld: true }]);
  doc.activeElement = doc.body;
  emit('focus');
  assert.equal(doc.activeElement, input);
  assert.ok(emit('keyup'));
});

test('missing keyup does not leak Alt into the next ordinary blur', () => {
  const { emit, doc, reports, calls } = setup();
  emit('keydown');
  for (let i = 0; i < 2; i++) {
    emit('blur');
    doc.activeElement = doc.body;
    emit('focus');
  }
  assert.equal(calls(), 1);
  assert.deepEqual(reports[1], { type: 'chatInputFocusState', windowsClient: true, focused: true, altHeld: false });
});

test('focus taken by another control cancels recovery even without keyup', () => {
  const { emit, doc, calls, input } = setup();
  emit('keydown');
  emit('blur');
  const search = {};
  doc.activeElement = search;
  emit('focus');
  assert.equal(doc.activeElement, search);
  doc.activeElement = input;
  emit('blur');
  doc.activeElement = doc.body;
  emit('focus');
  assert.equal(calls(), 0);
});

test('AltGraph, early release, non-Windows and disposed listeners do not restore', () => {
  for (const scenario of ['AltGraph', 'released', 'Linux', 'disposed']) {
    const { emit, doc, calls, reports, dispose } = setup(scenario === 'Linux' ? 'Linux' : 'Windows');
    if (scenario === 'disposed') dispose?.();
    emit('keydown', 'Alt', scenario === 'AltGraph');
    emit('blur');
    if (scenario === 'released') emit('keyup');
    doc.activeElement = doc.body;
    emit('focus');
    assert.equal(calls(), 0, scenario);
    if (scenario === 'Linux' || scenario === 'disposed') assert.deepEqual(reports, []);
  }
});
