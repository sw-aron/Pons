import assert from 'node:assert/strict';
import { test } from 'node:test';
import { chatActivity } from './chatActivity.ts';
import { turnActivity } from './chatTurns.ts';

const event = (seq, source, text) => ({ kind: 'event', seq, source, text, ts: 1700000000000 });
const tool = (seq, name, input, output) => [
  { seq, kind: 'tool_call', name, turn: 1, id: String(seq), input },
  { seq: seq + 1, kind: 'tool_result', turn: 1, id: String(seq), text: JSON.stringify(output) },
];

test('routine events without a turn go to activity while owner and unknown events remain visible', () => {
  const entries = [
    event(1, 'agent_finished', 'Agent finished in release: checks complete'),
    event(2, 'landed', 'Landed release'),
    event(3, 'chat_reply', 'The project answered your message: All done'),
    event(4, 'agent_finished', 'Agent failed in release'),
    event(5, 'chat_reply', 'Can I publish?'),
    event(6, 'approval_needed', 'Confirm publish'),
    event(7, 'checks_failed', 'Checks failed in release'),
    event(8, 'landed,trunk_red', 'Stop'),
    event(9, 'future_kind', 'Something new'),
  ];
  assert.deepEqual([...turnActivity(entries).hidden], [1, 2, 3]);
  const { updates } = chatActivity(entries);
  assert.deepEqual(updates.get('Lane · release').map(e => e.seq), [1, 2, 4, 7]);
  assert.equal([...updates.values()].flat().length, entries.length);
});

test('bind recorded logs to the same run and lane and never fetch project-wide workers', () => {
  const entries = [
    ...tool(1, 'mcp__pons__pons_agent_start', { lane: 'docs' }, { id: 'abc', model: 'model', running: true }),
    ...tool(3, 'pons_agent_log', { lane: 'docs' }, { lane: 'docs', id: 'xyz', output: 'wrong run' }),
    ...tool(5, 'pons_agents', {}, [{ id: 'xyz', lane: 'other' }]),
    ...tool(7, 'pons_test', { lane: 'docs' }, { passed: false }),
  ];
  const { workers, checks } = chatActivity(entries);
  assert.equal(workers.length, 1);
  assert.equal(workers[0].log, undefined);
  assert.equal(workers[0].state, 'Running');
  assert.equal(checks.get('docs'), 'Failed');
  const finished = chatActivity([...entries, ...tool(9, 'pons_agent_log', { lane: 'docs' },
    { lane: 'docs', id: 'abc', output: 'finished', exit_code: 0, duration_ms: 5000 })]);
  assert.equal(finished.workers[0].state, 'Done');
  assert.equal(finished.workers[0].log, 'finished');
  assert.equal(finished.workers[0].duration, 5000);
  assert.deepEqual(chatActivity([]).workers, []);
});

test('sources exclude unsent messages, avoid local links, and deduplicate GitHub issues', () => {
  const url = 'https://github.com/sw-aron/Pons/issues/299';
  const entries = [
    { kind: 'user', seq: 1, attachments: [{ name: 'private.txt' }], text: 'removed' },
    { kind: 'message_unsent', id: 1, seq: 2 },
    ...tool(3, 'Read', { file_path: '/local/file' }, {}),
    { seq: 5, kind: 'assistant', text: url + ' ' + url + ' javascript:alert(1)' },
  ];
  const { sources } = chatActivity(entries);
  assert.deepEqual(sources, [{ label: '/local/file' }, { label: 'sw-aron/Pons/issues/299', url }]);
});
