import test from 'node:test';
import assert from 'node:assert/strict';
import { taskProgress, activity, eventSummary, chatReport, stepSummary } from './chatActivity.ts';

test('project notices separate repeated instructions from the update', () => {
  const result = eventSummary("From the projects you're watching:\n- api: its main chat answered your message 123: Checks passed\n\nThe owner's instructions:\n- notify me", 'watch');
  assert.equal(result.line, "api: Checks passed");
  assert.equal(result.instructions, "- notify me");
  assert.ok(result.details.includes('123'));
});

test('agent launch is distinct from a final report', () => {
  const call = activity('pons_agent_start', { lane: 'auth', task: 'Fix login\nAnd test it' }, { is_error: false, text: '{"pid":12}' });
  assert.equal(call.title, 'Started agent · auth · Fix login');
  assert.ok(call.detail.includes('And test it'));
  assert.equal(activity('Agent', { description: 'Check app' }, { is_error: false, text: 'Tests passed\nMore' }).title, 'Agent report · Tests passed');
});

test('failed steps keep their error and command', () => {
  const call = activity('Bash', { command: 'echo a/b' }, { is_error: true, text: 'Error' });
  assert.equal(call.failed, true);
  assert.equal(call.detail, 'echo a/b\nError');
});

test('reports keep warnings separate and handle legacy combined logs', () => {
  const log = { running: false, exit_code: 0, output: 'legacy', truncated: false };
  assert.equal(chatReport(log).output, 'legacy');
  const split = { ...log, activity: 'events', stderr: 'warning', answer: 'Done' };
  assert.equal(chatReport(split).answer, 'Done');
  assert.equal(chatReport(split).output, 'events');
  assert.equal(chatReport(split).warnings, 'warning');
  assert.equal(chatReport({...split, running:true}).answer, '');
  assert.equal(chatReport({...split, exit_code:2}).state, 'Failed · exit 2');
});

test('agent summary counts paths once and uses only reported test totals', () => {
  const read = activity('Read', {file_path:'src/main.ts'});
  const edit = activity('Edit', {file_path:'src/main.ts'});
  assert.equal(stepSummary([read, read, edit], ['14 passed, 0 failed']), 'Files · 1 read, 1 edited · 14 passed, 0 failed');
  assert.equal(stepSummary([edit], ['Run 7 tests']), 'Files · 1 edited');
});

test('only standalone progress belongs outside the conversation', () => {
  const progress = { kind: 'event', source: 'task_progress', text: 'Task t7 tester running' };
  for (const step of ['sub-tasks', 'coder', 'tester', 'reviewer']) {
    assert.equal(taskProgress({ ...progress, text: `Task t7 ${step} running` }), true);
  }
  for (const e of [
    { ...progress, kind: 'user' },
    { ...progress, turn: 3 },
    { ...progress, source: 'task_status' },
    { ...progress, source: 'task_progress,approval_needed' },
    { ...progress, text: 'Task t7 failed' },
    { ...progress, text: 'Task t7 tester running\nNeeds approval' },
  ]) assert.equal(taskProgress(e), false);
});
