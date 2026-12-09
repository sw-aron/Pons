import assert from 'node:assert/strict';
import { test } from 'node:test';

const MIN = 60_000;
// This computer's two clocks. Only the first runs while it sleeps, or is changed.
let wall = 1_800_000_000_000;
let steady = 0;
Date.now = () => wall;
performance.now = () => steady;
const pass = (ms) => { wall += ms; steady += ms; };
const sleep = (ms) => { wall += ms; };
const { heardTime, msLeft, replyTime, ticks } = await import('./hostClock.ts');

let last = 0;
/** Another computer, whose clock is `skew` ahead of what's really the time. */
function computer(skew) {
  const id = `n${++last}`;
  const began = wall;
  let changed = 0; // this computer's clock isn't what really passed
  const time = () => began + skew + (wall - began) - changed;
  return {
    repo: `@machine:${id}:/a`,
    time,
    /** It says the time at once, or after `there` and `back`, with this computer asleep for `asleep` meanwhile. */
    say: ({ there = 0, back = 0, asleep = 0 } = {}) => {
      const sent = ticks();
      pass(there);
      const said = time();
      pass(back);
      sleep(asleep);
      heardTime(id, sent, said);
    },
    set clock(by) { wall += by; changed += by; },
  };
}

test('what another computer asks expires by its time, however wrong this one is', () => {
  for (const skew of [0, 31 * MIN, -31 * MIN, -MIN, 400 * 24 * 60 * MIN]) {
    const c = computer(skew);
    const at = c.time() + 30 * MIN;
    c.say();
    assert.equal(msLeft(c.repo, at), 30 * MIN, `${skew}`);
    pass(29 * MIN);
    assert.equal(msLeft(c.repo, at), MIN);
    pass(MIN);
    assert.equal(msLeft(c.repo, at), 0);
  }
  assert.equal(msLeft('/a', wall + 5), 5, "here it's this computer's time");
});

test("a computer that hasn't said its time decides itself what expired", () => {
  assert.equal(msLeft('@machine:nOlder:/a', 1), Infinity);
});

test('sleeping takes time', () => {
  const c = computer(-31 * MIN);
  const at = c.time() + 30 * MIN;
  c.say();
  sleep(10 * MIN);
  assert.equal(msLeft(c.repo, at), 20 * MIN);
  sleep(25 * MIN);
  assert.equal(msLeft(c.repo, at), -5 * MIN);
  c.say();
  assert.equal(msLeft(c.repo, at), -5 * MIN);
});

test("this computer's clock is changed", () => {
  const c = computer(5 * MIN);
  const at = c.time() + 30 * MIN;
  c.say();
  c.clock = -60 * MIN;
  assert.equal(msLeft(c.repo, at), 30 * MIN, 'put back');
  pass(MIN);
  assert.equal(msLeft(c.repo, at), 29 * MIN);
  // Put forward, it could have slept, until that computer is asked again.
  c.clock = 31 * MIN;
  assert.equal(msLeft(c.repo, at), -2 * MIN);
  c.say();
  assert.equal(msLeft(c.repo, at), 29 * MIN);
  // As it is after a sleep during which it was also put back.
  sleep(10 * MIN);
  c.clock = -60 * MIN;
  c.say();
  assert.equal(msLeft(c.repo, at), 19 * MIN);
});

test('slow and late answers change nothing', () => {
  const c = computer(-31 * MIN);
  const at = c.time() + 30 * MIN;
  c.say();
  for (const slow of [{ there: 20_000 }, { back: 20_000 }, { there: 1000, back: 4000 }]) c.say(slow);
  assert.equal(msLeft(c.repo, at), 30 * MIN - 45_000);
  // It answered, and this computer slept before it got it.
  c.say({ back: 100, asleep: 10 * MIN });
  assert.equal(msLeft(c.repo, at), 20 * MIN - 45_100);
  // Two answers that come in the other order.
  const id = c.repo.split(':')[1];
  const asked = [ticks(), c.time()];
  pass(5000);
  c.say();
  heardTime(id, ...asked);
  assert.equal(msLeft(c.repo, at), 20 * MIN - 50_100);
});

test("it's back, with its clock set right meanwhile", () => {
  const c = computer(-31 * MIN);
  c.say();
  pass(5 * MIN);
  const id = c.repo.split(':')[1];
  heardTime(id, ticks(), wall);
  assert.equal(msLeft(c.repo, wall + 30 * MIN), 30 * MIN);
});

test('the time is in what has approvals', () => {
  assert.equal(replyTime({ running: false, host_now: 5 }), 5);
  assert.equal(replyTime({ entries: [], status: { host_now: 6 } }), 6);
  assert.equal(replyTime([{ repo: '/a', host_now: 7 }, { repo: '/b' }, { repo: '/c', host_now: 8 }, null]), 8);
  for (const none of [null, undefined, 'x', 3, [], {}, { host_now: '5' }, { host_now: NaN }, { status: null }]) assert.equal(replyTime(none), null);
});
