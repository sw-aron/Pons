import assert from 'node:assert/strict';
import { test } from 'node:test';
import { callKey, turnActivity, suggestions } from './chatTurns.ts';
import { chatActivity } from "./chatActivity.ts";

const event = { kind: 'event', source: 'agent_finished', text: 'Agent finished in build', seq: 1 };
const user = { kind: 'user', seq: 1, from: 'human:owner', text: 'Status?' };
const start = { kind: 'turn_start', turn: 4, seq: 2, messages: [1] };
const call = { kind: 'tool_call', name: 'Read', turn: 4, seq: 3, id: 'first' };
const result = { kind: 'tool_result', turn: 4, seq: 4, id: 'first', text: 'done' };
const answer = { kind: 'assistant', turn: 4, seq: 8, text: 'Two checks failed. Blocked by permissions.' };
const end = { kind: 'turn_end', turn: 4, seq: 10, exit_code: 0 };
const status = { last_seq: 10, running: false, queued: 0 };

test('interleaved activity keeps one row, stable on stream and replay', () => {
  const stream = [user, start, call, result, { ...event, seq: 5 },
    { kind: 'turn_input', seq: 6, turn: 4, messages: [5] },
    { ...call, name: 'mcp__pons__pons_review', seq: 7, id: 'second' }];
  const replay = [...stream, answer, { ...answer, seq: 9 }, { ...end, result: answer.text }];
  const a = turnActivity(stream);
  const b = turnActivity(replay);
  assert.deepEqual([...a.groups], [...b.groups]);
  assert.deepEqual([...b.groups.keys()], [3]);
  assert.equal(b.groups.get(3).events.length, 1);
  assert.equal(b.groups.get(3).calls.length, 2);
  assert.equal(b.groups.get(3).quiet, undefined);
  assert.ok(b.spoke.has(4));
  assert.deepEqual(replay.filter(e => !b.hidden.has(e.seq) && e.kind === 'assistant'), [answer]);
});

test('quiet events fold the cost and details, never failures, approvals, unknowns or owner turns', () => {
  const quiet = turnActivity([event, start, end]);
  assert.equal(quiet.groups.get(2).quiet, end);
  assert.ok(quiet.hidden.has(10));
  for (const entry of [user, { ...event, text: 'Agent failed in build' },
    { ...event, source: 'agent_finished,checks_failed' }, { ...event, source: 'unknown' }]) {
    assert.equal(turnActivity([entry, start, end]).hidden.size, 0);
  }
  for (const e of [answer, { ...end, stopped: true }, { ...end, result: 'Needs attention' }]) {
    assert.ok(!turnActivity([event, start, e]).hidden.has(e.seq));
  }
  const failed = turnActivity([user, start, call, { ...result, is_error: true },
    { kind: 'approval_request', seq: 5 }, { kind: 'notice', seq: 6 }, end]);
  assert.deepEqual([...failed.hidden], [4]);
  assert.ok(failed.results.get(callKey(call)).is_error);
});

test('reused tool IDs bind to their own turn, missing calls retain visible results', () => {
  const other = { ...result, seq: 11, turn: 5, text: 'unpaired' };
  const view = turnActivity([call, result, other]);
  assert.equal(view.results.get(callKey(call)), result);
  assert.ok(!view.hidden.has(other.seq));
});

test('suggestions are local, bounded, and reconstructed on reconnect only for the latest owner turn', () => {
  const entries = [user, start, answer, end];
  const expected = { seq: 10, items: ['Show the failed check', 'Explain the blocker'] };
  assert.deepEqual(suggestions(entries, status), expected);
  assert.deepEqual(suggestions(structuredClone(entries), status), expected);
  for (const change of [{ running: true }, { queued: 1 }, { last_seq: 11 }, { approvals: [{}] }, { decisions: [{}] }]) {
    assert.equal(suggestions(entries, { ...status, ...change }), null);
  }
  for (const text of ['Checks failed but now pass.', 'Thanks!', 'No tests failed.', '0 checks failed.', '```sh\nchecks failed\n```']) {
    assert.equal(suggestions([user, start, { ...answer, text }, end], status), null);
  }
  assert.equal(suggestions([event, start, answer, end], status), null);
  assert.equal(suggestions([user, start, answer, end, { kind: 'notice', seq: 11 }], status), null);
  const many = { ...end, result: 'Checks failed. Tests failed. Blocked by a dependency. Two options.' };
  assert.equal(suggestions([user, start, many], status).items.length, 3);
});

test('verified task progress stays in the activity panel on stream and replay', () => {
  const updates = ['sub-tasks', 'coder', 'tester', 'reviewer'].map((step, seq) =>
    ({ kind: 'event', source: 'task_progress', seq: seq + 11, text: `Task t7 ${step} running` }));
  const visible = [
    { ...updates[0], seq: 15, source: 'task_status' },
    { ...updates[0], seq: 16, source: 'task_progress,checks_failed' },
    { ...updates[0], seq: 17, text: 'Task t7 failed' },
    { ...updates[0], seq: 18, turn: 5 },
    { ...updates[0], seq: 19, text: 'Task t7 reviewer running\nApproval needed' },
  ];
  const entries = [user, start, answer, end, ...updates, ...visible];
  for (const history of [entries, structuredClone(entries)]) {
    const { hidden, groups } = turnActivity(history);
    assert.deepEqual([...hidden], updates.map(e => e.seq));
    assert.equal(groups.size, 0);
    const panel = chatActivity(history).updates.get("task progress");
    assert.deepEqual(panel.slice(0, updates.length), updates);
  }
});
