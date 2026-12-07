import assert from 'node:assert/strict';
import { test } from 'node:test';
import { inactiveRows } from './sidebarInactive.ts';

const lane = { name: 'work', change_id: 'after-landing', status: 'landed', files: [], has_conflict: false };
const base = () => ({ lanes: [{ ...lane }], tasks: [], runs: [],
  agentQueues: { work: { items: [], paused: null, current: null } },
  landingQueue: [], approvals: [], openLane: null });

test('only known landed work folds; all attention and unknown states stay visible', () => {
  assert.equal(inactiveRows(base()).lanes.has('work'), true);
  const cases = [
    { lanes: [{ ...lane, status: 'open' }] },
    { lanes: [{ ...lane, status: 'future-status' }] },
    { lanes: [{ ...lane, files: [{ path: 'new' }] }] },
    { lanes: [{ ...lane, has_conflict: true }] },
    { openLane: 'work' }, { landingQueue: [{ lane: 'work' }] },
    { approvals: [{ lane: 'work', status: 'pending' }] },
    { agentQueues: {} }, { agentQueues: { work: null } },
    ...['lanes', 'runs', 'landingQueue', 'approvals'].map((key) => ({ [key]: null })),
    ...[{ items: [{}] }, { paused: {} }, { current: { running: true } }].map((q) =>
      ({ agentQueues: { work: { items: [], paused: null, current: null, ...q } } })),
    // Running, on an unknown change, or run since the landing.
    ...[{ running: true, change_id: 'before-landing' }, { exit_code: 0 }, { exit_code: 1, change_id: null },
      { exit_code: 0, change_id: 'after-landing' }, { exit_code: 1, change_id: 'after-landing' }].map((run) => ({ runs: [{ lane: 'work', ...run }] })),
  ];
  for (const change of cases) assert.equal(inactiveRows({ ...base(), ...change }).lanes.size, 0, JSON.stringify(change));
});

test('an agent run from before the landing does not keep a lane visible', () => {
  for (const exit_code of [0, 1, null]) {
    const run = { lane: 'work', running: false, exit_code, change_id: 'before-landing' };
    const facts = { ...base(), runs: [run], agentQueues: { work: { items: [], paused: null, current: run } } };
    assert.equal(inactiveRows(facts).lanes.has('work'), true);
    const tasks = [{ id: 'task', status: 'done', lane: 'work' }];
    assert.equal(inactiveRows({ ...facts, tasks }).tasks.has('task'), true);
    // The lane was removed; its run is still on record.
    assert.equal(inactiveRows({ ...facts, tasks, lanes: [] }).tasks.has('task'), true);
  }
});

test('finished task trees fold only after every remaining lane has landed', () => {
  const task = { id: 'task', status: 'done', lane: 'work' };
  const facts = { ...base(), tasks: [task] };
  assert.equal(inactiveRows(facts).tasks.has('task'), true);
  assert.equal(inactiveRows({ ...facts, lanes: [] }).tasks.has('task'), true);
  for (const change of [
    { lanes: [{ ...lane, status: 'open' }] },
    { runs: [{ lane: 'work', exit_code: 0 }] },
    { tasks: [{ ...task, tasks: [{ id: 'child', status: 'running' }] }] },
    { tasks: [{ ...task, status: 'unknown' }] },
    { tasks: [{ ...task, attempts: [{ lane: 'older' }] }],
      lanes: [lane, { ...lane, name: 'older', files: [{ path: 'unlanded' }] }] },
  ]) assert.equal(inactiveRows({ ...facts, ...change }).tasks.size, 0, JSON.stringify(change));
});
