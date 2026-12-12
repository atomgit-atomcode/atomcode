import { test } from 'node:test';
import assert from 'node:assert/strict';
import { STREAM_TEXT_WINDOW_MS, StreamTextFlush } from './streamTextFlush.ts';

/** A clock the test advances by hand, so a "50 ms" window costs no waiting. */
function fakeClock() {
  let next = 0;
  const jobs = new Map<number, () => void>();
  return {
    clock: {
      set: (callback: () => void, ms: number) => {
        const handle = ++next;
        jobs.set(handle, callback);
        return { handle, ms };
      },
      clear: (handle: unknown) => {
        jobs.delete((handle as { handle: number }).handle);
      },
    },
    armed: () => [...jobs.values()],
    windows: () => [...jobs.keys()].map((key) => key),
    run: () => {
      const due = [...jobs.values()];
      jobs.clear();
      for (const callback of due) callback();
    },
    size: () => jobs.size,
  };
}

function collector() {
  const emitted: string[] = [];
  return { emitted, emit: (text: string) => { emitted.push(text); } };
}

test('fragments inside one window commit as a single transcript update', () => {
  const { clock, run, size } = fakeClock();
  const { emitted, emit } = collector();
  const flush = new StreamTextFlush(emit, STREAM_TEXT_WINDOW_MS, clock);

  for (const fragment of ['a', 'b', 'c']) flush.push(fragment);
  // The window is armed once, not once per fragment: that is what decouples
  // Markdown's parse count from the model's chunking.
  assert.equal(size(), 1);
  assert.deepEqual(emitted, []);
  assert.equal(flush.buffered, 'abc');

  run();
  assert.deepEqual(emitted, ['abc']);
  assert.equal(flush.buffered, '');
  assert.equal(size(), 0);
});

test('the window re-arms for text that arrives after a commit', () => {
  const { clock, run, size } = fakeClock();
  const { emitted, emit } = collector();
  const flush = new StreamTextFlush(emit, STREAM_TEXT_WINDOW_MS, clock);

  flush.push('first');
  run();
  flush.push('second');
  assert.equal(size(), 1);
  run();
  assert.deepEqual(emitted, ['first', 'second']);
});

test('flush commits immediately, disarms the timer, and never double-emits', () => {
  const { clock, run, size } = fakeClock();
  const { emitted, emit } = collector();
  const flush = new StreamTextFlush(emit, STREAM_TEXT_WINDOW_MS, clock);

  flush.push('tool-visible text');
  flush.flush();
  assert.deepEqual(emitted, ['tool-visible text']);
  assert.equal(size(), 0);

  run(); // a stale timer must not re-emit what flush already committed
  assert.deepEqual(emitted, ['tool-visible text']);
});

test('flush with nothing buffered emits nothing', () => {
  const { clock } = fakeClock();
  const { emitted, emit } = collector();
  const flush = new StreamTextFlush(emit, STREAM_TEXT_WINDOW_MS, clock);

  flush.flush();
  assert.deepEqual(emitted, []);
});

test('discard drops the buffer so it cannot reach another transcript', () => {
  const { clock, run, size } = fakeClock();
  const { emitted, emit } = collector();
  const flush = new StreamTextFlush(emit, STREAM_TEXT_WINDOW_MS, clock);

  flush.push('belongs to the old session');
  flush.discard();
  assert.equal(flush.buffered, '');
  assert.equal(size(), 0);

  run();
  assert.deepEqual(emitted, []);
});

test('empty fragments arm no window', () => {
  const { clock, size } = fakeClock();
  const { emitted, emit } = collector();
  const flush = new StreamTextFlush(emit, STREAM_TEXT_WINDOW_MS, clock);

  flush.push('');
  assert.equal(size(), 0);
  flush.flush();
  assert.deepEqual(emitted, []);
});

test('the default window keeps parsing bounded to 20 commits per second', () => {
  assert.equal(STREAM_TEXT_WINDOW_MS, 50);
  const { clock, windows } = fakeClock();
  const flush = new StreamTextFlush(() => {}, STREAM_TEXT_WINDOW_MS, clock);
  flush.push('x');
  assert.deepEqual(windows(), [1]);
});
