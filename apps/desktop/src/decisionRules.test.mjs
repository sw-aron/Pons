import assert from 'node:assert/strict';
import { test } from 'node:test';
import * as phone from '../../mobile/lib/decisionRules.ts';
import * as desktop from './decisionRules.ts';
import { generalOf, generals } from './generalHomeRules.ts';
import { GENERAL, machineRepo, routeCommand } from './machineRoute.ts';

const { chatRead, decisionClosed, NO_DECISIONS, openCount } = desktop;

const machine = (id, o = {}) => ({ id, name: id, this: false, online: true, state: 'connected', os: 'macos', one_general: true, general_home: false, ...o });
const book = machine('nBook', { this: true });
const mini = machine('nMini', { general_home: true });
const studio = machine('nStudio');
const ask = (id, o = {}) => ({ id, question: `${id}?`, options: [], state: 'open', created_at: 1000, ...o });
const read = (...decisions) => ({ decisions, error: null });
const questions = (all) => Object.fromEntries(Object.entries(all.byChat).map(([repo, c]) => [repo, c.decisions.map((d) => d.question)]));

/** The sidebar's rows, which read every General that's listed. */
function look(all, machines, forNow, answers) {
  const listed = generals(machines, generalOf(machines, forNow)).map((g) => g.repo);
  for (const repo of Object.keys(all.byChat)) if (!listed.includes(repo)) all = chatRead(all, repo, null);
  for (const repo of listed) all = chatRead(all, repo, read(...(answers[repo] ?? [])));
  return all;
}
const there = (m) => machineRepo(m.id, GENERAL);
// The same id, asked at the same moment, in each.
const answers = {
  [GENERAL]: [ask(1, { question: 'here' })],
  [there(mini)]: [ask(1, { question: 'mini' })],
  [there(studio)]: [ask(1, { question: 'studio' })],
};
const everything = { [GENERAL]: ['here'], [there(mini)]: ['mini'], [there(studio)]: ['studio'] };

test("moving General, or this computer's for now, hides nobody's decisions", () => {
  let all = NO_DECISIONS;
  const homes = [
    [[book, mini, studio], null],
    [[book, machine('nMini'), { ...studio, general_home: true }], null],
    [[{ ...book, general_home: true }, machine('nMini'), studio], null],
    [[book, machine('nMini'), studio], null],
    [[book, mini, studio], { home: 'nMini', back: false }],
    [[book, mini, studio], null],
  ];
  for (const [machines, forNow] of homes) {
    all = look(all, machines, forNow, answers);
    assert.deepEqual(questions(all), everything);
    assert.equal(openCount(all.byChat), 3);
  }
  // The home is away: what's asked there can't be answered, the rest can.
  all = look(all, [book, { ...mini, online: false, state: 'offline' }, studio], { home: 'nMini', back: true }, answers);
  assert.deepEqual(questions(all), { [GENERAL]: ['here'], [there(studio)]: ['studio'] });
  all = look(all, [book, mini, studio], null, answers);
  assert.deepEqual(questions(all), everything);
});

test('the same id on another computer is another decision', () => {
  const all = decisionClosed(look(NO_DECISIONS, [book, mini, studio], null, answers), there(mini), answers[there(mini)][0]);
  assert.deepEqual(questions(all), { ...everything, [there(mini)]: [] });
  // And goes to the computer that asked.
  const request = { method: 'chat_decision_answer', params: { id: 1, option: 'Yes' } };
  assert.equal(routeCommand('pons', { repo: GENERAL, request }), null);
  for (const m of [mini, studio]) {
    const { machine: to, args } = routeCommand('pons', { repo: there(m), request });
    assert.deepEqual([to, args.repo, args.request], [m.id, GENERAL, request]);
  }
});

test("a late answer doesn't bring back what was decided", () => {
  let all = look(NO_DECISIONS, [book, mini], null, answers);
  const [d] = answers[there(mini)];
  all = decisionClosed(all, there(mini), d);
  // Asked for before that, or with one that's new.
  all = chatRead(all, there(mini), read(d));
  assert.equal(openCount(all.byChat), 1);
  all = chatRead(all, there(mini), read(d, ask(2, { question: 'another' })));
  // A chat that starts over counts from 1 again.
  all = chatRead(all, there(mini), read(ask(1, { question: 'again', created_at: 2000 })));
  assert.deepEqual(questions(all)[there(mini)], ['again']);
  // It went away as it was answered.
  all = chatRead(all, there(mini), null);
  all = decisionClosed(all, there(mini), ask(1, { created_at: 2000 }));
  assert.deepEqual(questions(all), { [GENERAL]: ['here'] });
  all = chatRead(all, there(mini), read(ask(1, { question: 'again', created_at: 2000 })));
  assert.deepEqual(questions(all)[there(mini)], []);
});

// The phone has its own copy of these (L138).
for (const [app, rules] of [['desktop', desktop], ['phone', phone]]) {
  const { CLOSED_PANEL, newestDecision, panelRead, stillSend, tapAllowed, TAP_GUARD_MS, UNDO_MS } = rules;
  const opened = (...decisions) => ({ ...panelRead(CLOSED_PANEL, decisions), open: true });

  test(`${app}: the panel starts closed and stays open while nothing is new`, () => {
    const first = panelRead(CLOSED_PANEL, [ask(1), ask(2)]);
    assert.equal(first.open, false);
    const open = opened(ask(1), ask(2));
    // Read again: the same object, so a render doesn't set state forever.
    assert.equal(panelRead(open, [ask(1), ask(2)]), open);
    assert.equal(panelRead(CLOSED_PANEL, []), CLOSED_PANEL);
    // One was answered: the rest stay up.
    assert.equal(panelRead(open, [ask(2)]).open, true);
  });

  test(`${app}: the panel closes when none are left or a new one arrives`, () => {
    const none = panelRead(opened(ask(1)), []);
    assert.equal(none.open, false);
    assert.equal(panelRead(none, [ask(2)]).open, false);
    assert.equal(panelRead(opened(ask(1)), [ask(1), ask(2)]).open, false);
    assert.equal(panelRead(opened(ask(1), ask(2)), [ask(2), ask(3)]).open, false);
    // A chat that started over counts from 1 again.
    assert.equal(panelRead(opened(ask(1)), [ask(1, { created_at: 2000 })]).open, false);
  });

  test(`${app}: the toggle previews the newest question`, () => {
    assert.equal(newestDecision([]), undefined);
    const list = [ask(2, { created_at: 3000 }), ask(3, { created_at: 2000 })];
    assert.equal(newestDecision(list).id, 2);
    assert.equal(newestDecision([ask(4), ask(5)]).id, 5);
    assert.deepEqual(list.map((d) => d.id), [2, 3]);
  });

  test(`${app}: a tap right after the panel changes is ignored`, () => {
    assert.equal(TAP_GUARD_MS, 600);
    assert.equal(tapAllowed(10_000, 10_000), false);
    assert.equal(tapAllowed(10_000, 10_000 + TAP_GUARD_MS - 1), false);
    assert.equal(tapAllowed(10_000, 10_000 + TAP_GUARD_MS), true);
  });

  test(`${app}: an answer goes after the undo window, not long after`, () => {
    assert.equal(UNDO_MS, 4000);
    assert.equal(stillSend(10_000, 10_000 + UNDO_MS), true);
    // The app was suspended and the timer fired on resume.
    assert.equal(stillSend(10_000, 10_000 + 60_000), false);
  });
}
