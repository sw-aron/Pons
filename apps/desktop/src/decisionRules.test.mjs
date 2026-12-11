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

// decision-sync: answered on the Decisions page, then the answer is taken back
// (unsent, or the queue cleared) and the chat opens the decision again. Its
// card shows it; the page and the sidebar's count must too.
test('a decision answered here that opens again shows again', () => {
  let all = look(NO_DECISIONS, [book, mini], null, answers);
  const [d] = answers[there(mini)];
  all = decisionClosed(all, there(mini), d);
  assert.deepEqual(questions(all)[there(mini)], []);
  // The chat has it closed ...
  all = chatRead(all, there(mini), read());
  // ... then open again: the same id, asked at the same moment.
  all = chatRead(all, there(mini), read(d));
  assert.deepEqual(questions(all)[there(mini)], ['mini']);
  assert.equal(openCount(all.byChat), 2);
  // Answered here again, it goes until the chat says otherwise.
  all = decisionClosed(all, there(mini), d);
  all = chatRead(all, there(mini), read(d));
  assert.deepEqual(questions(all)[there(mini)], []);
  // A read that failed says nothing about it.
  all = chatRead(all, there(mini), { decisions: [], error: 'offline' });
  all = chatRead(all, there(mini), read(d));
  assert.deepEqual(questions(all)[there(mini)], []);
});

// The phone has its own copy of these (L138).
test('closing another decision does not acknowledge a server read', () => {
  const a = ask(1), b = ask(2);
  let all = chatRead(NO_DECISIONS, 'project', read(a, b));
  all = decisionClosed(all, 'project', a);
  all = decisionClosed(all, 'project', b);
  all = chatRead(all, 'project', read(a, b));
  assert.deepEqual(questions(all).project, [], 'a late read must not restore either answer');
});

// Reads, events and replies carry the chat's decisions_rev (decision-sync).
const readAt = (rev, ...decisions) => ({ decisions, error: null, rev });

test('an answer reopened before any closed read is visible again', () => {
  const d = ask(1);
  let all = chatRead(NO_DECISIONS, 'project', readAt(1, d));
  // The answer's reply gives the decision the revision it closed at.
  all = decisionClosed(all, 'project', { ...d, rev: 2 });
  // A read from before the answer, still in flight: hidden.
  all = chatRead(all, 'project', readAt(1, d));
  assert.deepEqual(questions(all).project, []);
  // The owner unsends before the sidebar's next read. No read saw it closed.
  // These are successful reads after the unsend, not an old in-flight read.
  for (let i = 0; i < 3; i++) all = chatRead(all, 'project', readAt(3, d));
  assert.deepEqual(questions(all).project, ['1?']);
  // And a read older than that, arriving late, doesn't undo it.
  all = chatRead(all, 'project', readAt(2));
  assert.deepEqual(questions(all).project, ['1?']);
});

test('with revisions, a late read never undoes a newer one', () => {
  const a = ask(1), b = ask(2);
  let all = chatRead(NO_DECISIONS, 'project', readAt(5, a, b));
  // Dismissed elsewhere: the event's read is newer.
  all = chatRead(all, 'project', readAt(6, b));
  all = chatRead(all, 'project', readAt(5, a, b));
  assert.deepEqual(questions(all).project, ['2?']);
  // A failed read keeps what's shown and says why.
  all = chatRead(all, 'project', { decisions: [], error: 'offline', rev: 4 });
  assert.deepEqual([questions(all).project, all.byChat.project.error], [['2?'], 'offline']);
  // Closed here after a read already that new: nothing to guard.
  all = chatRead(all, 'project', readAt(8));
  all = decisionClosed(all, 'project', { ...b, rev: 7 });
  assert.equal(all.closed.size, 0);
  // Closed here, then another closed elsewhere before the reply's read: the
  // read at the reply's revision or later decides, and keeps it hidden.
  const c = ask(3);
  all = chatRead(all, 'project', readAt(9, c, a));
  all = decisionClosed(all, 'project', { ...c, rev: 10 });
  all = chatRead(all, 'project', readAt(9, c, a));
  assert.deepEqual(questions(all).project, ['1?']);
  all = chatRead(all, 'project', readAt(11));
  assert.deepEqual([questions(all).project, all.closed.size], [[], 0]);
});

for (const [app, rules] of [['desktop', desktop], ['phone', phone]]) {
  const { CLOSED_PANEL, newestDecision, panelRead, stillSend, tapAllowed, TAP_GUARD_MS, UNDO_MS } = rules;
  const opened = (...decisions) => ({ ...panelRead(CLOSED_PANEL, decisions), open: true });

  test(`${app}: a status with older decisions keeps the ones shown`, () => {
    const { statusRead } = rules;
    const shown = { running: false, decisions: [], decisions_rev: 6 };
    const late = { running: true, decisions: [ask(1)], decisions_rev: 5 };
    assert.deepEqual(statusRead(shown, late), { running: true, decisions: [], decisions_rev: 6 });
    assert.equal(statusRead(shown, { ...late, decisions_rev: 6 }).decisions.length, 1);
    assert.equal(statusRead(null, late), late);
    // A host without revisions: as before, the latest wins.
    const old = { running: true, decisions: [ask(1)] };
    assert.equal(statusRead(shown, old), old);
    assert.equal(statusRead({ decisions: [] }, late), late);
  });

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
