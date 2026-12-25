import { test } from 'node:test';
import assert from 'node:assert/strict';
import { askDecision, decisionNotice, draftKey, readQuestion, saveQuestion } from './decisionFollowUp.ts';

const decision = { id: 7, created_at: 100, state: 'open', rev: 5 };
const remote = '@machine:mini:/work';
const home = '/work';
const values = new Map();
globalThis.sessionStorage = {
  getItem: key => values.get(key),
  setItem: (key, value) => values.set(key, value),
  removeItem: key => values.delete(key),
};

test('questions contain no answer fields, retry without duplication and target the owning computer', async () => {
  const calls = [];
  const send = async (repo, id, body) => {
    calls.push({ repo, id, body });
    if (calls.length === 1) throw new Error('unreachable');
    return { decision };
  };
  await assert.rejects(askDecision(remote, decision, 'ELI5', send), /unreachable/);
  await askDecision(home, decision, 'ELI5', send);
  await askDecision(remote, decision, 'ELI5', send);
  await askDecision(remote, decision, 'Can I undo that?', send);
  const [first, local, retry, later] = calls;
  assert.deepEqual(retry, first);
  assert.equal(first.repo, remote);
  assert.equal(first.id, 7);
  assert.deepEqual(first.body, { clarify: 'ELI5', request_id: first.body.request_id, expected_rev: 5 });
  assert.ok(first.body.request_id);
  assert.notEqual(local.body.request_id, first.body.request_id);
  assert.notEqual(later.body.request_id, first.body.request_id);
  assert.equal(later.body.clarify, 'Can I undo that?');
});

test('open decision identity and revision must match the response', async () => {
  for (const patch of [{ state: 'withdrawn' }, { id: 8 }, { rev: 6 }, { created_at: 102 }]) {
    await assert.rejects(askDecision(home, decision, 'Explain', async () => ({ decision: { ...decision, ...patch } })), /changed/);
  }
});

test('draft identity includes device, decision and creation, independent of composer', () => {
  const key = draftKey(remote, decision);
  saveQuestion(key, 'Explain the second choice');
  assert.equal(readQuestion(draftKey(home, decision)), '');
  assert.equal(readQuestion(draftKey(remote, { ...decision, created_at: 101 })), '');
  assert.equal(readQuestion(key), 'Explain the second choice');
  saveQuestion(key, '');
  assert.equal(readQuestion(key), '');
});

test('notice recognition is anchored, multiline and plain text', () => {
  assert.deepEqual(decisionNotice('Decision 7 · Explanation: Why?\n1. <script>'), {
    id: 7, heading: 'Explanation', text: 'Why?\n1. <script>',
  });
  assert.equal(decisionNotice('Decision 7 · You asked: ELI5').id, 7);
  assert.equal(decisionNotice('Other Decision 7 · Explanation: no'), null);
});
