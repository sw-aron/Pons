import assert from 'node:assert/strict';
import { test } from 'node:test';
import { useModules } from './testModules.mjs';

test('a failed remote waiting read waits for the normal poll or a new event', async () => {
  let subscribe;
  let poll;
  let remoteEvent;
  let now = 100_000;
  let remoteReads = 0;
  const old = { window: globalThis.window, document: globalThis.document, now: Date.now };
  globalThis.window = { setInterval: (f) => { poll = f; return 1; } };
  globalThis.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
  Date.now = () => now;
  globalThis.waitingTest = {
    useSyncExternalStore: (start, get) => { subscribe = start; return get(); },
    api: { generalWaiting: async (id) => { if (!id) return []; remoteReads++; throw new Error('permission denied'); } },
    machineStore: {
      get: () => [{ id: 'nMini', name: 'Mini', this: false, one_general: true, online: true, state: 'connected' }],
      subscribe: () => () => {},
    },
    onEvent: (_name, handler) => { remoteEvent = handler; return () => {}; },
  };
  const mocks = {
    react: 'export const useSyncExternalStore = (...args) => globalThis.waitingTest.useSyncExternalStore(...args);',
    './api': 'export const { api, machineStore, onEvent } = globalThis.waitingTest; export const machineUp = m => m.online && m.state === "connected";',
    './ui': 'export const repoLabels = () => new Map();',
  };
  const hooks = useModules(mocks);
  const flush = () => new Promise((resolve) => setImmediate(resolve));
  let stop;
  try {
    const { useWaiting } = await import('./waiting.ts');
    useWaiting();
    stop = subscribe(() => {});
    await flush();
    assert.equal(remoteReads, 1);
    now += 4000;
    poll();
    await flush();
    assert.equal(remoteReads, 1, 'failure alone is not a chat event');
    now += 26_000;
    poll();
    await flush();
    assert.equal(remoteReads, 2);
    remoteEvent({ machine: 'nMini', event: { type: 'chat', event: 'status' } });
    now += 4000;
    poll();
    await flush();
    assert.equal(remoteReads, 3, 'a real event still refreshes promptly');
  } finally {
    stop?.();
    hooks.deregister();
    globalThis.window = old.window;
    globalThis.document = old.document;
    Date.now = old.now;
    delete globalThis.waitingTest;
  }
});
