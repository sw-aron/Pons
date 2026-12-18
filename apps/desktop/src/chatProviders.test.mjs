import assert from 'node:assert/strict';
import { test } from 'node:test';
import * as desktop from './chatProviders.ts';
import * as phone from '../../../packages/pons-client/src/chatProviders.ts';
import * as desktopQuestions from './questions.ts';
import * as phoneQuestions from '../../../packages/pons-client/src/questions.ts';

for (const [surface, rules, questions] of [['desktop', desktop, desktopQuestions], ['phone', phone, phoneQuestions]]) {
  test(`${surface}: unknown cost never becomes a zero-dollar estimate`, () => {
    assert.equal(rules.chatCost(0.001, 0, true), 'est. <$0.01');
    assert.equal(rules.chatCost(0, 2), 'unknown');
    assert.equal(rules.chatCost(0, 0, true), 'unknown');
    assert.equal(rules.chatCost(1.25, 2), 'est. $1.25 + unknown');
    assert.equal(rules.chatCost(1.25, 0), 'est. $1.25');
  });
  test(`${surface}: release limits and provider efforts`, () => {
    for (const phrase of ['General and project chats', 'Ask mode', 'read-only']) assert.ok(rules.CODEX_SWITCH.includes(phrase));
    assert.deepEqual(rules.chatModels(['gpt-6-sol'], ['gpt-6.1-sol']), ['gpt-6-sol']);
    assert.deepEqual(rules.chatModels([], ['gpt-6.1-sol']), ['gpt-6.1-sol']);
    assert.ok(!rules.chatEfforts('codex').includes('max'));
    assert.ok(rules.chatEfforts('claude').includes('max'));
  });
  test(`${surface}: question IDs distinguish repeated question text`, () => {
    const qs = questions.askQuestions({ questions: [
      { id: 'first', question: 'Choose?', options: [{ label: 'A' }] },
      { id: 'second', question: 'Choose?', isSecret: true, options: [] },
    ] });
    assert.deepEqual(questions.questionAnswers(qs, [{ labels: ['A'], other: '' }, { labels: [], other: 'custom' }]), { first: 'A', second: 'custom' });
    assert.equal(qs[1].isSecret, true);
    assert.equal(questions.questionAnswers(qs, []), null);
    const claude = questions.askQuestions({ questions: [{ question: 'Choose?', options: [{ label: 'A' }] }] });
    assert.deepEqual(questions.questionAnswers(claude, [{ labels: ['A'], other: '' }]), { 'Choose?': 'A' });
  });
}

test('desktop GPT picker explains availability and recovery', () => {
  assert.match(desktop.codexPickerHint(false, null, true), /project’s main chat/);
  assert.equal(desktop.codexPickerHint(true, 'Enable the orchestrator role', true), 'Enable the orchestrator role');
  assert.match(desktop.codexPickerHint(true, null, true), /Settings › Agents/);
  assert.match(desktop.codexPickerHint(true), /GPT via Codex/);
});
