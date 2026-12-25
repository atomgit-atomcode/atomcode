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

test('a late lock release cannot remove a newer subscription from the same tab', () => {
  const channel = browser();
  const releases = new Map<string, () => void>();
  const locks = {
    request(name: string, _options: LockOptions, granted: () => void) {
      releases.set(name, granted);
      return Promise.resolve();
    },
  } as unknown as LockManager;
  const a = createTerminalFollow('a', channel(), locks);
  const peer = channel();
  a.set(true);
  const first = 'atomcode-terminal-follow:b:1';
  const second = 'atomcode-terminal-follow:b:2';
  peer.postMessage({from: 'b', follows: true, lock: first});
  peer.postMessage({from: 'b', follows: true, lock: second});
  releases.get(first)!();
  assert.equal(a.leads(), false);
  releases.get(second)!();
  assert.equal(a.leads(), true);
});

test('a cached page stays silent until restored', () => {
  const channel = browser();
  const a = createTerminalFollow('a', channel());
  a.set(true);
  a.leave();
  const b = createTerminalFollow('b', channel());
  b.set(true);
  assert.equal(b.leads(), true);
  a.comeBack();
  assert.equal(b.leads(), false);
  assert.equal(a.leads(), false);
});

test('leaving before a lock is granted never announces a stale subscription', () => {
  const channel = browser();
  let grant!: () => void;
  const locks = {
    request(_name: string, granted: () => void) {
      grant = granted;
      return Promise.resolve();
    },
  } as unknown as LockManager;
  const a = createTerminalFollow('a', channel(), locks);
  a.set(true);
  const b = createTerminalFollow('b', channel());
  b.set(true);
  a.leave();
  grant();
  assert.equal(b.leads(), true);
});

test('when locks are denied, announcements still protect the other window', async () => {
  const channel = browser();
  const locks = {
    request: () => Promise.reject(new Error('denied')),
  } as unknown as LockManager;
  const a = createTerminalFollow('a', channel(), locks);
  const b = createTerminalFollow('b', channel());
  b.set(true);
  a.set(true);
  await Promise.resolve();
  assert.equal(b.leads(), false);
  a.leave();
  assert.equal(b.leads(), true);
});
