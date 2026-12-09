import assert from 'node:assert/strict';
import { test } from 'node:test';
import { generalOf } from './generalHomeRules.ts';
import { useModules } from './testModules.mjs';

test('failed machine discovery never selects a local General or forgets a known home', async () => {
  const events = new Map();
  let answer = () => { throw new Error('temporarily unavailable'); };
  const mocks = {
    '@tauri-apps/api/core': 'export const invoke = (...args) => globalThis.machineTest.invoke(...args);',
    '@tauri-apps/api/event': 'export const listen = (...args) => globalThis.machineTest.listen(...args);',
    './mock': 'export const mock = () => { throw new Error("unexpected preview call"); };',
  };
  const hooks = useModules(mocks);
  const oldWindow = globalThis.window;
  const oldInterval = globalThis.setInterval;
  let poll;
  globalThis.window = { __TAURI_INTERNALS__: {}, dispatchEvent() {} };
  globalThis.setInterval = (callback) => { poll = callback; return 1; };
  globalThis.machineTest = {
    invoke: async (command) => { assert.equal(command, 'machines'); return answer(); },
    listen: async (name, handler) => { events.set(name, handler); return () => {}; },
  };
  const flush = () => new Promise((resolve) => setImmediate(resolve));
  try {
    const { machineStore } = await import('./api.ts');
    const stop = machineStore.subscribe(() => {});
    await flush();
    assert.equal(machineStore.get(), null);
    assert.equal(generalOf(machineStore.get(), null), null);

    const home = { id: 'nMini', name: 'Mini', this: false, online: false, state: 'offline', general_home: true };
    answer = () => [home];
    poll();
    await flush();
    assert.equal(generalOf(machineStore.get(), null).repo, '@machine:nMini:@general');

    answer = () => { throw new Error('temporarily unavailable'); };
    events.get('pons://machines-changed')({ payload: {} });
    await flush();
    assert.equal(generalOf(machineStore.get(), null).repo, '@machine:nMini:@general');

    // A successful empty list still means this computer is on its own.
    answer = () => [];
    poll();
    await flush();
    assert.equal(generalOf(machineStore.get(), null).repo, '@general');
    stop();
  } finally {
    hooks.deregister();
    globalThis.window = oldWindow;
    globalThis.setInterval = oldInterval;
    delete globalThis.machineTest;
  }
});
