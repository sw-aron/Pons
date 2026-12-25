import assert from 'node:assert/strict';
import { test } from 'node:test';
import { threadPolling, threadTimings } from './threadPolling.ts';

test('a send during a stale initial read skips the idle wait exactly once', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const poll = threadPolling();
  poll.wake();
  poll.wake();
  let reads = 0;
  const next = async () => {
    await poll.wait(false);
    reads++;
  };
  void next();
  await Promise.resolve();
  assert.equal(reads, 1);
  const pending = next();
  t.mock.timers.tick(2499);
  await Promise.resolve();
  assert.equal(reads, 1);
  t.mock.timers.tick(1);
  await pending;
  assert.equal(reads, 2);
});

test('a wake during sleep is immediate and faster reads stop after the initial burst', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const poll = threadPolling();
  const idle = poll.wait(false);
  poll.wake();
  await idle;
  for (const ms of [60, 100, 160, 250, 400, 400]) {
    let ready = false;
    const promise = poll.wait(true).then(() => { ready = true; });
    t.mock.timers.tick(ms - 1);
    await Promise.resolve();
    assert.equal(ready, false);
    t.mock.timers.tick(1);
    await promise;
    assert.equal(ready, true);
  }
});

test('first text is counted before completion, without older history, tools or another chat', () => {
  const marks = [];
  const a = threadTimings((...args) => marks.push(args));
  const b = threadTimings((...args) => marks.push(args));
  const rows = [
    { seq: 1, turn: 2, kind: 'assistant', text: 'before the follow-up' },
    { seq: 2, kind: 'user', text: 'private message' },
    { seq: 3, turn: 2, kind: 'turn_input', messages: [2] },
    { seq: 4, turn: 2, kind: 'tool_call', name: 'private tool' },
    { seq: 5, turn: 2, kind: 'assistant', text: ' ' },
  ];
  a.acknowledged(2, 10);
  a.committed(rows);
  a.committed(rows);
  rows.push({ seq: 6, kind: 'assistant', turn: 2, text: 'first private phrase' });
  b.committed(rows);
  assert.deepEqual(marks, [['acknowledged', 10]]);
  a.committed(rows);
  a.committed(rows);
  assert.deepEqual(marks, [['acknowledged', 10], ['first-text', 10]]);
  rows.push({ seq: 7, kind: 'turn_end', turn: 2, result: 'first private phrase' });
  a.committed(rows);
  a.committed(rows);
  assert.deepEqual(marks, [['acknowledged', 10], ['first-text', 10], ['complete', 10]]);
});

test('failed or stopped turns without prose do not report a first answer', () => {
  const marks = [];
  const sample = threadTimings((phase) => marks.push(phase));
  sample.acknowledged(1, 50);
  sample.committed([
    { seq: 2, turn: 1, kind: 'turn_start', messages: [1] },
    { seq: 3, turn: 1, kind: 'turn_end', stopped: true },
  ]);
  assert.deepEqual(marks, ['acknowledged', 'complete']);
});

test('a visible prefix counts once for its own starting message, never a steer', () => {
  const samples = [];
  const tracker = threadTimings((phase, start) => samples.push([phase, start]));
  tracker.acknowledged(8, 10);
  tracker.acknowledged(10, 20);
  const entries = [{ kind: 'turn_start', turn: 3, messages: [8], seq: 9 },
    { kind: 'turn_input', turn: 3, messages: [10], seq: 11 }];
  tracker.committed(entries, 4);
  assert.equal(samples.length, 2);
  tracker.committed(entries, 3);
  tracker.committed(entries, 3);
  assert.deepEqual(samples.slice(2), [['first-text', 10]]);
  tracker.committed([...entries, { kind: 'assistant', turn: 3, seq: 12, text: 'Final' }]);
  assert.deepEqual(samples.slice(2), [['first-text', 10], ['first-text', 20]]);
});
