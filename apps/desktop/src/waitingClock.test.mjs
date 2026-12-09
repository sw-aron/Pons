import assert from 'node:assert/strict';
import { test } from 'node:test';
import { useModules } from './testModules.mjs';

// The app's own store and calls, with a fake other computer behind them.
test("what waits on another computer expires, counts down and sorts by that computer's time", async () => {
  const MIN = 60_000;
  let steady = 0;
  let wall = 1_800_000_000_000;
  const BEHIND = -31 * MIN; // its clock; or this one is ahead
  const theirs = () => wall + BEHIND;
  const events = new Map();
  let poll;
  let machines = [{ id: 'nMini', name: 'Mini', this: false, one_general: true, general_home: true, online: true, state: 'connected' }];
  let fails = false;
  let reads = 0;
  const answers = [];
  const ask = (id, created_at, expires_at) => ({ id, category: 'tool', tool: 'Bash', input: {}, summary: '', requester: 'chat', lane: null, created_at, expires_at, status: 'pending' });
  const asked = theirs();
  const remote = ask(1, asked, asked + 30 * MIN);
  let here = [ask(1, wall - 5 * MIN, wall + 25 * MIN), ask(2, wall, wall + 35 * MIN)];

  Date.now = () => wall;
  performance.now = () => steady;
  const pass = (ms) => { wall += ms; steady += ms; };
  const sleep = (ms) => { wall += ms; };
  globalThis.window = { __TAURI_INTERNALS__: {}, dispatchEvent() {}, setInterval: (f) => { poll = f; return 1; } };
  globalThis.setInterval = () => 1;
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  let get;
  let subscribe;
  globalThis.clockTest = {
    useSyncExternalStore: (s, g) => { subscribe = s; get = g; return g(); },
    listen: async (name, handler) => { events.set(name, handler); return () => {}; },
    invoke: async (command, args) => {
      if (command === 'machines') return machines;
      const { method, params } = args.request;
      if (command === 'pons') return method === 'general_waiting' ? [{ repo: '/a', name: 'a', approvals: here, host_now: wall }] : assert.fail(method);
      assert.equal(command, 'machine_pons');
      if (method === 'chat_answer') {
        answers.push([args.machine, args.repo, params]);
        return { ...remote, status: 'allowed' };
      }
      reads++;
      if (fails) throw new Error("couldn't reach it");
      const pending = theirs() < remote.expires_at;
      return [{ repo: '/a', name: 'a', approvals: pending ? [remote] : [], ...(pending ? { host_now: theirs() } : {}) }];
    },
  };
  useModules({
    react: 'export const useSyncExternalStore = (...args) => globalThis.clockTest.useSyncExternalStore(...args);',
    '@tauri-apps/api/core': 'export const invoke = (...args) => globalThis.clockTest.invoke(...args);',
    '@tauri-apps/api/event': 'export const listen = (...args) => globalThis.clockTest.listen(...args);',
    './mock': 'export const mock = () => { throw new Error("unexpected preview call"); };',
    './ui': 'export const repoLabels = () => new Map();',
  });
  const flush = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r)); };
  const tick = async () => { poll(); await flush(); };
  const { api } = await import('./api.ts');
  const { useWaiting } = await import('./waiting.ts');
  const { msLeft } = await import('./hostClock.ts');
  const { timeLeft } = await import('./waitingRules.ts');
  const there = '@machine:nMini:/a';
  useWaiting();
  subscribe(() => {});
  await flush();
  await tick();
  const list = () => get().items.map((i) => i.repo);
  const item = () => get().items.find((i) => i.repo === there);

  // Going by this computer's clock it expired a minute ago.
  assert.deepEqual(list(), ['/a', there, '/a']);
  assert.equal(msLeft(there, item().approval.expires_at), 30 * MIN);
  assert.deepEqual([item().approval.created_at, item().approval.expires_at], [asked, asked + 30 * MIN], 'as that computer has them');
  await api.chatAnswer(there, 1, true, false, item().approval.created_at);
  assert.deepEqual(answers, [['nMini', '/a', { id: 1, allow: true, asked_at: asked }]]);

  // This computer sleeps. The next look is right away, and it's the same one.
  let before = reads;
  sleep(22 * MIN);
  fails = true;
  await tick();
  assert.equal(reads, before + 1);
  assert.equal(timeLeft(msLeft(there, item().approval.expires_at)), '8 min left');
  // And then at the usual pace.
  before = reads;
  for (let i = 0; i < 10; i++) { pass(2000); await tick(); }
  assert.equal(reads, before);

  // It's away, and back.
  const changed = async (state) => {
    machines = [{ ...machines[0], state, online: state === 'connected' }];
    events.get('pons://machines-changed')({ payload: {} });
    await flush();
  };
  await changed('offline');
  assert.equal(item(), undefined);
  pass(6 * MIN);
  fails = false;
  await changed('connected');
  await tick();
  assert.equal(timeLeft(msLeft(there, item().approval.expires_at)), '2 min left');

  // It expires when it does there, though there's no telling.
  fails = true;
  pass(MIN);
  await tick();
  assert.ok(item());
  pass(MIN);
  await tick();
  assert.equal(item(), undefined);

  // This computer's clock is put back an hour: it's still asked.
  here = [];
  fails = false;
  before = reads;
  wall -= 60 * MIN;
  for (let i = 0; i < 16; i++) { pass(2000); await tick(); }
  assert.equal(reads, before + 1);
});
