import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createTerminalFollow, type FollowChannel } from './terminalFollow.ts';

function browser() {
  const open: FollowChannel[] = [];
  return () => {
    const channel: FollowChannel = {
      onmessage: null,
      postMessage: data => { for (const other of open) if (other !== channel) other.onmessage?.({ data }); },
    };
    open.push(channel);
    return channel;
  };
}

test('the only window on the terminal\'s session takes the terminal along', () => {
  const channel = browser();
  const a = createTerminalFollow('a', channel());
  const b = createTerminalFollow('b', channel());
  assert.equal(a.leads(), false, 'not on the terminal\'s session');
  a.set(true);
  assert.equal(a.leads(), true);
  assert.equal(b.leads(), false);
});
test('two windows on it do not drag each other, until one leaves', () => {
  const channel = browser();
  const a = createTerminalFollow('a', channel());
  a.set(true);
  // Opened later: it learns of the first by asking.
  const b = createTerminalFollow('b', channel());
  b.set(true);
  assert.equal(a.leads(), false);
  assert.equal(b.leads(), false);
  b.set(false);
  assert.equal(a.leads(), true);
});
test('a closed window is forgotten and one restored from the page cache counts again', () => {
  const channel = browser();
  const a = createTerminalFollow('a', channel());
  const b = createTerminalFollow('b', channel());
  a.set(true); b.set(true);
  b.leave();
  assert.equal(a.leads(), true);
  b.comeBack();
  assert.equal(a.leads(), false);
  assert.equal(b.leads(), false);
});
test('without a channel a window speaks for itself', () => {
  const a = createTerminalFollow('a', null);
  a.set(true);
  assert.equal(a.leads(), true);
});
