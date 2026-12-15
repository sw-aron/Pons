import assert from 'node:assert/strict';
import { test } from 'node:test';
import * as desktop from './chatProviders.ts';
import * as phone from '../../../packages/pons-client/src/chatProviders.ts';
import * as desktopQuestions from './questions.ts';
import * as phoneQuestions from '../../../packages/pons-client/src/questions.ts';

for (const [surface, rules, questions] of [['desktop', desktop, desktopQuestions], ['phone', phone, phoneQuestions]]) {
  test(`${surface}: unknown cost never becomes a zero-dollar estimate`, () => {
    assert.equal(rules.chatCost(0, 2), 'unknown');
    assert.equal(rules.chatCost(0, 0, true), 'unknown');
    assert.equal(rules.chatCost(1.25, 2), 'est. $1.25 + unknown');
    assert.equal(rules.chatCost(1.25, 0), 'est. $1.25');
  });
  test(`${surface}: release limits and provider efforts`, () => {
    for (const phrase of ['Experimental', 'Ask only', 'no native writes or network', 'no steering', 'no images', 'General stays on Claude']) assert.ok(rules.CODEX_RELEASE_ONE.includes(phrase));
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
