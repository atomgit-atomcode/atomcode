import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  STREAM_TEXT_FLUSH_MS,
  StreamTextBuffer,
  type StreamTextScheduler,
} from './streamTextFlush.ts';

function fakeScheduler() {
  const jobs = new Map<number, () => void>();
  let nextId = 1;
  const scheduler: StreamTextScheduler = {
    schedule(callback) {
      const id = nextId++;
      jobs.set(id, callback);
      return id;
    },
    cancel(handle) {
      jobs.delete(handle as number);
    },
  };
  return {
    scheduler,
    jobs,
    runAll() {
      const pending = [...jobs.values()];
      jobs.clear();
      for (const callback of pending) callback();
    },
  };
}

test('a burst of chunks reaches the transcript as one update', () => {
  const clock = fakeScheduler();
  const flushed: string[] = [];
  const buffer = new StreamTextBuffer(text => flushed.push(text), 50, clock.scheduler);

  buffer.push('Hello');
  buffer.push(', ');
  buffer.push('world');
  assert.deepEqual(flushed, [], 'nothing is written before the flush window');
  assert.equal(clock.jobs.size, 1, 'the burst shares one scheduled flush');

  clock.runAll();
  assert.deepEqual(flushed, ['Hello, world']);
  assert.equal(clock.jobs.size, 0);
});

test('a later burst schedules its own flush', () => {
  const clock = fakeScheduler();
  const flushed: string[] = [];
  const buffer = new StreamTextBuffer(text => flushed.push(text), 50, clock.scheduler);

  buffer.push('a');
  clock.runAll();
  buffer.push('b');
  buffer.push('c');
  clock.runAll();

  assert.deepEqual(flushed, ['a', 'bc']);
});

test('flushNow writes buffered text and cancels the scheduled flush', () => {
  const clock = fakeScheduler();
  const flushed: string[] = [];
  const buffer = new StreamTextBuffer(text => flushed.push(text), 50, clock.scheduler);

  buffer.push('before tool');
  buffer.flushNow();
  assert.deepEqual(flushed, ['before tool']);
  assert.equal(clock.jobs.size, 0, 'the timer must not run a second time');

  clock.runAll();
  assert.deepEqual(flushed, ['before tool']);
});

test('flushNow with nothing buffered writes nothing', () => {
  const clock = fakeScheduler();
  const flushed: string[] = [];
  const buffer = new StreamTextBuffer(text => flushed.push(text), 50, clock.scheduler);

  buffer.flushNow();
  assert.deepEqual(flushed, []);
  assert.equal(clock.jobs.size, 0);
});

test('empty chunks do not schedule a flush', () => {
  const clock = fakeScheduler();
  const flushed: string[] = [];
  const buffer = new StreamTextBuffer(text => flushed.push(text), 50, clock.scheduler);

  buffer.push('');
  assert.equal(clock.jobs.size, 0);
  assert.deepEqual(flushed, []);
});

test('dispose drops buffered text and ignores later chunks', () => {
  const clock = fakeScheduler();
  const flushed: string[] = [];
  const buffer = new StreamTextBuffer(text => flushed.push(text), 50, clock.scheduler);

  buffer.push('gone');
  buffer.dispose();
  assert.equal(clock.jobs.size, 0);

  buffer.push(' after unmount');
  buffer.flushNow();
  clock.runAll();
  assert.deepEqual(flushed, []);
});

test('the default window stays short enough to look live', () => {
  assert.ok(STREAM_TEXT_FLUSH_MS > 0);
  assert.ok(STREAM_TEXT_FLUSH_MS <= 100);
});
