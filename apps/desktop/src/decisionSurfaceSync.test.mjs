import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { test } from 'node:test';
import ts from 'typescript';
import { useModules } from './testModules.mjs';

// Run the real surface callbacks and status setters. Rendering children and
// native UI/transport are stubbed; responses are explicitly released in order.
function surface(module, overrides = {}) {
  const slots = [], effects = [], cleanups = [];
  let cursor = 0;
  const same = (a, b) => a && b && a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
  const react = {
    useState(initial) {
      const i = cursor++;
      if (!(i in slots)) slots[i] = typeof initial === 'function' ? initial() : initial;
      return [slots[i], (value) => { slots[i] = typeof value === 'function' ? value(slots[i]) : value; }];
    },
    useRef(value) { return slots[cursor++] ??= { current: value }; },
    useMemo(fn, deps) {
      const i = cursor++;
      if (!same(slots[i]?.deps, deps)) slots[i] = { value: fn(), deps };
      return slots[i].value;
    },
    useEffect(fn, deps) {
      const i = cursor++;
      if (!same(slots[i], deps)) {
        slots[i] = deps;
        effects.push(() => { cleanups[i]?.(); cleanups[i] = fn(); });
      }
    },
  };
  react.useCallback = (fn, deps) => react.useMemo(() => fn, deps);
  react.useLayoutEffect = react.useEffect;
  const jsx = (type, props) => ({ type, props });
  const mocks = { react, 'react/jsx-runtime': { jsx, jsxs: jsx }, ...overrides };
  const url = new URL(module, import.meta.url).href;
  const source = ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
    compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext, jsx: ts.JsxEmit.ReactJSX },
  }).outputText;
  const imports = new Map();
  const ast = ts.createSourceFile('surface.js', source, ts.ScriptTarget.ESNext, true, ts.ScriptKind.JS);
  for (const node of ast.statements) {
    if (!ts.isImportDeclaration(node)) continue;
    const spec = node.moduleSpecifier.text;
    if (spec.endsWith('/decisionRules')) continue;
    const names = node.importClause?.namedBindings?.elements ?? [];
    imports.set(spec, names.map((e) => e.propertyName?.text ?? e.name.text));
  }
  globalThis.decisionSurfaceMocks = mocks;
  const hooks = registerHooks({
    resolve(spec, context, next) {
      if (context.parentURL === url && spec.endsWith('/decisionRules')) {
        return next(new URL('./decisionRules.ts', import.meta.url).href, context);
      }
      if (context.parentURL === url && imports.has(spec)) {
        const body = imports.get(spec).map((name) =>
          `export const ${name} = globalThis.decisionSurfaceMocks[${JSON.stringify(spec)}]?.[${JSON.stringify(name)}] ?? (() => null);`).join('\n');
        return { url: `data:text/javascript,${encodeURIComponent(body + '\n//' + url)}`, shortCircuit: true };
      }
      return next(spec, context);
    },
    load(target, context, next) {
      if (target === url) return { format: 'module', source, shortCircuit: true };
      return next(target, context);
    },
  });
  return {
    url,
    react,
    render(fn) {
      cursor = 0;
      const tree = fn();
      effects.splice(0).forEach((run) => run());
      return tree;
    },
    close() {
      cleanups.forEach((stop) => stop?.());
      hooks.deregister();
      delete globalThis.decisionSurfaceMocks;
    },
  };
}

function find(tree, type) {
  if (!tree || typeof tree !== 'object') return undefined;
  if (tree.type === type) return tree.props;
  for (const child of [tree.props?.children].flat(Infinity)) {
    const found = find(child, type);
    if (found) return found;
  }
}

const tick = () => new Promise((done) => setImmediate(done));
const decision = (id) => ({ id, created_at: 1000, state: 'open', question: `${id}?` });

test('desktop: a dismissal reply cannot acknowledge other unseen decision changes', async () => {
  const h = surface('./views/ChatPanel.tsx', { './Decisions': { ChatDecisions: 'decisions' } });
  let release;
  const polls = [];
  const [a, b] = [decision(1), decision(2)];
  const before = { repo: 'project', last_seq: 10, decisions: [a, b], decisions_rev: 5 };
  const source = {
    open: async () => ({ entries: [], status: before }),
    log: (opts) => { polls.push(opts); return new Promise((done) => { release = done; }); },
  };
  try {
    const { ChatPanel } = await import(h.url);
    const render = () => h.render(() => ChatPanel({ repo: 'project', source, reloadKey: 'project', kind: 'main' }));
    render();
    await tick();
    // Elsewhere B was dismissed at 6. This surface dismisses A at 7,
    // receiving only A, before its outstanding poll at 6 arrives.
    find(render(), 'decisions').onDone({ ...a, state: 'dismissed', rev: 7 }, null);
    render();
    release({ entries: [], status: { ...before, decisions: [a], decisions_rev: 6 } });
    await tick();
    assert.deepEqual({
      decisions: find(render(), 'decisions').decisions,
      acknowledgedUnseenRevision: polls.at(-1).decisionsRev >= 7,
    }, { decisions: [], acknowledgedUnseenRevision: false },
    'hide A without rejecting the poll that removes B or claiming its unseen full revision');
    assert.equal(polls.at(-1).decisionsRev, 6);
    release({ entries: [], status: { ...before, decisions: [], decisions_rev: 7 } });
    await tick();
    assert.deepEqual(find(render(), 'decisions').decisions, []);
    assert.equal(polls.at(-1).decisionsRev, 7, 'acknowledge revision 7 only after reading its full snapshot');
  } finally { h.close(); }
});

test('phone: dismiss acknowledges its reply even while an older poll is in flight', async () => {
  const d = decision(1);
  const before = { repo: 'project', last_seq: 10, decisions: [d], decisions_rev: 5 };
  let release, followed, polls = 0;
  const client = {
    chatOpen: async () => ({ entries: [], status: before }),
    chatLog: () => { polls++; return new Promise((done) => { release = done; }); },
    decisionDismiss: async () => ({ ...d, state: 'dismissed', rev: 6 }),
  };
  const session = { client, events: { state: 'closed' }, subscribe: () => () => {}, me: {}, demo: false, host: {} };
  const chatModule = {};
  const h = surface('../../mobile/app/chat.tsx', {
    'react-native': { StyleSheet: { create: (s) => s } },
    'expo-router': { Stack: {}, useLocalSearchParams: () => ({ repo: 'project' }), useRouter: () => ({}) },
    '../lib/theme': { useTheme: () => ({}), space: {} },
    '../lib/session': { useClient: () => client, useSession: () => session, canWrite: () => true },
    '../lib/hooks': { usePoll: () => ({ data: [] }) },
    '../lib/chat': chatModule,
    '../components/Chat': { ChatView: 'chat' },
    '../components/Decisions': { Decisions: 'decisions' },
  });
  globalThis.decisionSurfacePhone = { react: h.react, session };
  const hooks = useModules({
    react: 'export const { useState, useRef, useCallback, useEffect, useMemo, useLayoutEffect } = globalThis.decisionSurfacePhone.react;',
    'expo-router': 'export const useFocusEffect = fn => globalThis.decisionSurfacePhone.react.useEffect(fn, [fn]);',
    '@pons/client': 'export const errorText = String; export const GENERAL_CHAT = "@general";',
    './session': 'export const useSession = () => globalThis.decisionSurfacePhone.session;',
  });
  try {
    const { useFollowChat } = await import('../../mobile/lib/chat.ts');
    hooks.deregister();
    chatModule.useFollowChat = (...args) => (followed = useFollowChat(...args));
    const { default: MainChat } = await import(h.url);
    const render = () => h.render(() => MainChat());
    render();
    await tick();
    render();
    const pending = followed.refresh();
    const card = find(find(render(), 'chat').aboveComposer, 'decisions');
    await card.dismiss(d.id);
    // No live event is needed to acknowledge a successful local mutation.
    render();
    const acknowledged = followed.status;
    release({ entries: [], status: before });
    await pending;
    render();
    assert.deepEqual({ afterDismiss: acknowledged.decisions, afterPoll: followed.status.decisions },
      { afterDismiss: [], afterPoll: [] }, 'acknowledge the dismissal and reject the delayed poll');
    assert.equal(acknowledged.decisions_rev, 5, 'a partial reply leaves the full snapshot revision alone');
    assert.equal(polls, 2, 'the refresh requested during the old poll starts as soon as it finishes');
    release({ entries: [], status: { ...before, decisions: [], decisions_rev: 6 } });
    await tick();
    render();
    assert.equal(followed.status.decisions_rev, 6);
    assert.deepEqual(followed.status.decisions, []);
  } finally {
    hooks.deregister();
    h.close();
    delete globalThis.decisionSurfacePhone;
  }
});
