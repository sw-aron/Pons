import assert from 'node:assert/strict';
import { test } from 'node:test';
import { useModules } from './testModules.mjs';

// Drive the phone's actual hook with deferred HTTP responses and an SSE
// callback. Only React's hook storage/effect scheduling and Expo are stubbed;
// status application and request ordering are the production code.
test('phone: a delayed poll cannot reopen a decision closed by a live event', async () => {
  const slots = [], pending = [], cleanups = [];
  let cursor = 0, listener, resolve;
  const same = (a, b) => a && b && a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
  const react = {
    useState(initial) {
      const i = cursor++;
      if (!(i in slots)) slots[i] = typeof initial === 'function' ? initial() : initial;
      return [slots[i], (value) => { slots[i] = typeof value === 'function' ? value(slots[i]) : value; }];
    },
    useRef(value) {
      const i = cursor++;
      return slots[i] ??= { current: value };
    },
    useMemo(fn, deps) {
      const i = cursor++;
      if (!same(slots[i]?.deps, deps)) slots[i] = { value: fn(), deps };
      return slots[i].value;
    },
    useCallback(fn, deps) {
      const i = cursor++;
      if (!same(slots[i]?.deps, deps)) slots[i] = { fn, deps };
      return slots[i].fn;
    },
    useEffect(fn, deps) {
      const i = cursor++;
      if (!same(slots[i], deps)) {
        slots[i] = deps;
        pending.push(() => { cleanups[i]?.(); cleanups[i] = fn(); });
      }
    },
  };
  react.useLayoutEffect = react.useEffect;
  const session = {
    client: {}, events: { state: 'open' },
    subscribe(fn) { listener = fn; return () => { listener = undefined; }; },
  };
  globalThis.decisionPhoneTest = { react, session };
  const hooks = useModules({
    react: 'export const { useState, useRef, useCallback, useEffect, useMemo, useLayoutEffect } = globalThis.decisionPhoneTest.react;',
    'expo-router': 'export const useFocusEffect = fn => globalThis.decisionPhoneTest.react.useEffect(fn, [fn]);',
    '@pons/client': 'export const errorText = String; export const GENERAL_CHAT = "@general";',
    './session': 'export const useSession = () => globalThis.decisionPhoneTest.session;',
  });
  try {
    const { useFollowChat } = await import('../../mobile/lib/chat.ts');
    const load = () => new Promise((done) => { resolve = done; });
    const render = () => {
      cursor = 0;
      const value = useFollowChat('project', load, 'project');
      pending.splice(0).forEach((effect) => effect());
      return value;
    };
    const d = { id: 1, created_at: 1000, state: 'open', question: 'Pay for X?' };
    // Dismissal has no transcript entry: last_seq is equal in both snapshots.
    // decisions_rev orders them: the dismissal raised it.
    const open = { repo: 'project', last_seq: 10, decisions: [d], decisions_rev: 5 };
    render();
    resolve({ entries: [], status: open });
    await new Promise((done) => setImmediate(done));
    const chat = render();
    assert.deepEqual(chat.status.decisions, [d]);
    const refreshing = chat.refresh();
    listener({ type: 'chat', repo: 'project', event: 'status', status: { ...open, decisions: [], decisions_rev: 6 } });
    assert.deepEqual(render().status.decisions, []);
    resolve({ entries: [], status: open });
    await refreshing;
    assert.deepEqual(render().status.decisions, [], 'the older HTTP read must not undo the live dismissal');
    // Something newer (it was opened again) does show.
    listener({ type: 'chat', repo: 'project', event: 'status', status: { ...open, decisions_rev: 7 } });
    assert.deepEqual(render().status.decisions, [d]);
    // So does a reply to what's done here, when it's the newest.
    render().setStatus({ ...open, decisions: [], decisions_rev: 8 });
    assert.deepEqual(render().status.decisions, []);
    render().setStatus({ ...open, decisions_rev: 7 });
    assert.deepEqual(render().status.decisions, [], 'an overtaken reply is older too');
  } finally {
    cleanups.forEach((stop) => stop?.());
    hooks.deregister();
    delete globalThis.decisionPhoneTest;
  }
});
