import assert from 'node:assert/strict';
import { test } from 'node:test';
import { registerHooks } from 'node:module';
import { readFileSync } from 'node:fs';
import ts from 'typescript';

// Exercise the actual card handlers and phone transcript reducer without a
// browser or a native runtime. Only their UI/platform dependencies are fakes.
const desktop = new URL('./views/ApprovalCards.tsx', import.meta.url).href;
const mobile = new URL('../../mobile/components/Chat.tsx', import.meta.url).href;
const mocks = {
  react: `export const useRef = value => ({ current: value });
    export const useState = value => [typeof value === 'function' ? value() : value, () => {}];
    export const useMemo = f => f(); export const useEffect = () => {};
    export const useLayoutEffect = () => {}; export const useId = () => 'card';`,
  'react/jsx-runtime': `export const jsx = (type, props) => ({ type, props }); export const jsxs = jsx; export const Fragment = 'fragment';`,
  '../api': 'export const api = { threadAnswer: (...args) => globalThis.threadAnswer(...args), chatAnswer: (...args) => globalThis.answerCard(...args) }; export const errorText = String;',
  '../questions': 'export const askQuestions = () => []; export const emptyPick = () => ({}); export const questionAnswers = () => ({}); export const togglePick = () => {}; export const typeOther = () => {};',
  '../hostClock': 'export const msLeft = (_repo, at) => at - Date.now();',
  '../ui': 'export const confirmDialog = async () => true; export const ErrorBox = "error"; export const Spinner = "spinner";',
  '../waiting': 'export const justMoved = () => false; export const moved = () => {}; export const reloadWaiting = async repo => globalThis.reloaded.push(repo);',
  '../approvals.css': '',
  '@pons/client': 'export const chatCost = () => null; export const waitingMessages = () => []; export const askQuestions = () => []; export const emptyPick = () => ({}); export const questionAnswers = () => ({}); export const togglePick = () => {}; export const typeOther = () => {}; export const insertTokens = () => {}; export const removeAttachmentToken = () => {}; export const splitAttachmentTokens = () => []; export const syncAttachmentTokens = () => {}; export const renumberAttachmentTokens = () => {};',
  'expo-image-picker': '',
  'react-native': 'export const ActivityIndicator = "spinner", FlatList = "list", Image = "image", KeyboardAvoidingView = "view", Modal = "modal", Platform = {}, Pressable = "button", ScrollView = "scroll", Text = "text", TextInput = "input", View = "view", StyleSheet = { create: x => x, hairlineWidth: 1 };',
  'react-native-safe-area-context': 'export const useSafeAreaInsets = () => ({});',
  '../lib/confirm': 'export const choose = () => {}; export const confirm = () => {};',
  '../lib/theme': 'export const mono = "mono", space = {}, useTheme = () => ({});',
  './Markdown': 'export const Markdown = "markdown";',
  './Secrets': 'export const SecretRequestCard = "secret";',
  './ui': 'export const Button = "button", ErrorBox = "error";',
};
const hooks = registerHooks({
  resolve(specifier, context, next) {
    if ([desktop, mobile].includes(context.parentURL) && Object.hasOwn(mocks, specifier)) {
      return { url: `data:text/javascript,${encodeURIComponent(mocks[specifier])}`, shortCircuit: true };
    }
    if (context.parentURL === desktop && specifier === '../threadAnswers') {
      return { url: new URL('./threadAnswers.ts', import.meta.url).href, shortCircuit: true };
    }
    if (context.parentURL === desktop && specifier === '../waitingRules') {
      return { url: new URL('./waitingRules.ts', import.meta.url).href, shortCircuit: true };
    }
    if (context.parentURL === mobile && specifier === '../lib/chatActivity') {
      return { url: new URL('../lib/chatActivity.ts', mobile).href, shortCircuit: true };
    }
    return next(specifier, context);
  },
  load(url, context, next) {
    if (![desktop, mobile].includes(url)) return next(url, context);
    return { format: 'module', shortCircuit: true, source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
      compilerOptions: { jsx: ts.JsxEmit.ReactJSX, module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ESNext },
    }).outputText };
  },
});
const { ApprovalCard, requestEntry } = await import(desktop);
const { chatItems, ApprovalCard: PhoneApprovalCard } = await import(mobile);
hooks.deregister();

const pending = {
  id: 1, created_at: Date.now(), expires_at: Date.now() + 60_000, status: 'pending',
  category: 'tool', tool: 'Bash', input: { command: 'npm install' }, summary: 'install', requester: 'chat',
};
const request = { ...requestEntry(pending), seq: 10 };
const buttons = node => !node || typeof node !== 'object' ? [] : [
  ...(node.type === 'button' ? [node] : []),
  ...[node.props?.children].flat(Infinity).flatMap(buttons),
];

test('General and project cards send both choices to the requesting repo and refresh it', async () => {
  for (const repo of ['/project-a', '/project-b', '@machine:mini:/project-a']) {
    for (const entry of [request, requestEntry(pending)]) {
      for (const always of [false, true]) {
        let sent;
        let answered;
        globalThis.reloaded = [];
        globalThis.answerCard = async (...args) => {
          sent = args;
          return { ...pending, status: 'allowed', always };
        };
        const card = ApprovalCard({ repo, entry, pending, onAnswered: error => { answered = error; } });
        const actions = buttons(card);
        assert.equal(actions.length, 3, 'Allow, Always allow and Deny in both views');
        const action = actions[always ? 1 : 0];
        assert.equal(action.props.disabled, false);
        action.props.onClick();
        await new Promise(resolve => setImmediate(resolve));
        assert.deepEqual(sent, [repo, pending.id, true, always, pending.created_at]);
        assert.equal(answered, null);
        assert.deepEqual(globalThis.reloaded, [repo]);
      }
    }
  }
  delete globalThis.answerCard;
  delete globalThis.reloaded;
});

for (const always of [false, true]) {
  test(`phone clears an answered card before status catches up (always=${always})`, () => {
    const answer = { kind: 'approval_answer', id: pending.id, seq: 11, ts: Date.now(), status: 'allowed', always, by: 'human:owner' };
    const [item] = chatItems([request, answer], [pending]);
    assert.equal(item.approval.status, 'allowed');
    assert.equal(item.approval.always, always);
    assert.equal(item.approval.answered_by, 'human:owner');
    const render = approval => {
      const card = PhoneApprovalCard({ approval, canAnswer: true, onAnswer: async () => {} });
      return card.type(card.props);
    };
    assert.equal(buttons(render(item.approval)).length, 0, 'answered phone card has no actions');
    const waiting = chatItems([request], [pending])[0].approval;
    assert.equal(waiting.status, 'pending');
    assert.equal(buttons(render(waiting)).length, 3, 'unanswered card retains its choices');
  });
}

test('independent desktop cards never send project requests or persistent grants', async () => {
  const sent = [];
  globalThis.reloaded = [];
  globalThis.threadAnswer = async (...args) => { sent.push(args); return { status: 'allowed' }; };
  const card = { ...pending, thread_request: { thread_id: 'one', receipt: 'a'.repeat(64), can_allow: true } };
  const render = (threadId, approval) => buttons(ApprovalCard({ repo: '@thread:one', entry: request, threadId, pending: approval }));
  assert.ok(render('two', card).every(x => x.props.disabled));
  assert.ok(render('one', pending).every(x => x.props.disabled));
  const held = render('one', { ...card, thread_request: { ...card.thread_request, can_allow: false } });
  assert.deepEqual(held.map(x => x.props.disabled), [true, false]);
  const actions = render('one', card);
  assert.equal(actions.length, 2);
  actions[0].props.onClick();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(sent, [['one', card, true]]);
  assert.deepEqual(globalThis.reloaded, []);
  delete globalThis.reloaded;
  delete globalThis.threadAnswer;
});
