import { test } from 'node:test';
import assert from 'node:assert/strict';
import { RECAP_AWAY_MS, RecapWait } from './turnRecap.ts';

function page() {
  let now = 0;
  const timers = new Map<number, { at: number; run: () => void }>();
  const state = { hidden: false, asked: [] as string[] };
  const wait = new RecapWait(() => state.hidden, {
    set: (run, ms) => { const id = timers.size + now + 1; timers.set(id, { at: now + ms, run }); return id; },
    clear: (id) => { timers.delete(id as number); },
  });
  return {
    state, wait,
    hide() { state.hidden = true; wait.left(); },
    show() { state.hidden = false; wait.back(); },
    end(name: string) { wait.turnEnded(() => state.asked.push(name)); },
    pass(ms: number) {
      now += ms;
      for (const [id, timer] of [...timers]) if (timer.at <= now) { timers.delete(id); timer.run(); }
    },
  };
}

test('a turn is not recapped while its page is in sight, however long that is', () => {
  const p = page();
  p.end('one');
  p.pass(RECAP_AWAY_MS * 10);
  assert.deepEqual(p.state.asked, []);
});

test('the wait runs from the later of leaving and the end of the turn', () => {
  const after = page();
  after.end('left after it');
  after.pass(RECAP_AWAY_MS);
  after.hide();
  after.pass(RECAP_AWAY_MS - 1);
  assert.deepEqual(after.state.asked, []);
  after.pass(1);
  assert.deepEqual(after.state.asked, ['left after it']);

  const during = page();
  during.hide();
  during.pass(RECAP_AWAY_MS);
  during.end('left during it');
  during.pass(RECAP_AWAY_MS - 1);
  assert.deepEqual(during.state.asked, []);
  during.pass(1);
  assert.deepEqual(during.state.asked, ['left during it']);
});

test('coming back calls the wait off and leaving again starts it over', () => {
  const p = page();
  p.end('one');
  p.hide();
  p.pass(RECAP_AWAY_MS - 1);
  p.show();
  p.pass(RECAP_AWAY_MS);
  assert.deepEqual(p.state.asked, []);
  p.hide();
  p.pass(RECAP_AWAY_MS);
  assert.deepEqual(p.state.asked, ['one']);
});

test('one turn is recapped once, and a turn that gets none puts down the last', () => {
  const p = page();
  p.end('one');
  p.hide();
  p.pass(RECAP_AWAY_MS);
  p.show();
  p.hide();
  p.pass(RECAP_AWAY_MS);
  assert.deepEqual(p.state.asked, ['one']);
  p.end('two');
  p.wait.turnEnded();
  p.pass(RECAP_AWAY_MS);
  assert.deepEqual(p.state.asked, ['one']);
});
