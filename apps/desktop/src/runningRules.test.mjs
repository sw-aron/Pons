import assert from 'node:assert/strict';
import { test } from 'node:test';
import * as phone from '../../mobile/lib/runningRules.ts';
import * as desktop from './runningRules.ts';

const call = (id, name, input, o = {}) => ({ kind: 'tool_call', seq: 1, ts: 1000, turn: 3, id, name, input, ...o });
const result = (id) => ({ kind: 'tool_result', seq: 2, ts: 2000, turn: 3, id, is_error: false, text: '', truncated: false });
const task = (id, o = {}) => ({ id, description: '', task_type: 'local_bash', started_at: 500, ...o });

for (const [name, r] of [['desktop', desktop], ['phone', phone]]) {
  test(`${name}: one line, cut to fit`, () => {
    assert.equal(r.oneLine('  while true;\n  do curl x;\tdone  '), 'while true; do curl x; done');
    assert.equal(r.oneLine('abcdefghij', 6), 'abcde…');
    assert.equal(r.oneLine('abc', 6), 'abc');
  });

  test(`${name}: elapsed time`, () => {
    assert.equal(r.elapsedText(-5), '0s');
    assert.equal(r.elapsedText(8_900), '8s');
    assert.equal(r.elapsedText(185_000), '3m 05s');
    assert.equal(r.elapsedText(3_720_000), '1h 02m');
  });

  test(`${name}: elapsed time counts on the chat's computer's clock`, () => {
    const skew = r.hostSkew(10_000, 4_000);
    assert.equal(skew, 6_000);
    assert.equal(r.hostSkew(undefined, 4_000), 0);
    const row = { startedAt: 9_000 };
    // Here it's 5000, there 11000: running 2 s.
    assert.equal(r.rowElapsed(row, 5_000, skew), '2s');
  });

  test(`${name}: tool calls in a few words`, () => {
    assert.equal(r.callLabel('Bash', { command: 'gh run watch 123' }), 'gh run watch 123');
    assert.equal(r.callLabel('Task', { description: 'Review the lane' }), 'Task Review the lane');
    assert.equal(r.callLabel('mcp__pons__pons_land', { lane: 'x' }), 'pons_land');
    assert.equal(r.callLabel('Read', { file_path: '/a/b.ts' }), 'Read /a/b.ts');
    assert.equal(r.callLabel('Bash', null), 'Bash');
  });

  test(`${name}: nothing runs without a status`, () => {
    assert.deepEqual(r.runningRows(null, []), []);
    assert.deepEqual(r.runningRows({ running: false }, [call('c1', 'Bash', { command: 'ls' })]), []);
  });

  test(`${name}: the running turn's open calls, then background tasks`, () => {
    const status = {
      running: true,
      turn: 3,
      foreground_tasks: [task('f1', { tool_use_id: 'c2', stopping: true })],
      background_tasks: [
        task('b2', { command: 'npm run dev', started_at: 900 }),
        task('b1', { description: 'Watch CI', started_at: 100, tool_use_id: 'c0' }),
      ],
      host_now: 5000,
    };
    const entries = [
      call('c0', 'Bash', { command: 'gh run watch' }, { turn: 3, ts: 50 }),
      call('old', 'Bash', { command: 'sleep 1' }, { turn: 2 }),
      call('c1', 'mcp__pons__pons_test', {}, { ts: 1200 }),
      result('c1'),
      call('c2', 'Bash', { command: 'cargo build\n  --release' }, { ts: 1500 }),
      call('c3', 'Task', { description: 'Explore the repo' }, { ts: 1400 }),
    ];
    const rows = r.runningRows(status, entries, 40);
    assert.deepEqual(rows.map((x) => [x.key, x.where, x.text, x.stopId, x.stopping]), [
      // The turn's foreground calls show without Stop, even with a task (a Bash call moves to the background
      // after 30 s; stopping the turn stops it sooner).
      ['call:c3', 'foreground', 'Task Explore the repo', null, false],
      ['call:c2', 'foreground', 'cargo build --release', null, false],
      // c0 went to the background: it's b1's row. Previous turns' calls aren't running.
      ['task:b1', 'background', 'Watch CI', 'b1', false],
      ['task:b2', 'background', 'npm run dev', 'b2', false],
    ]);
    assert.equal(rows[1].full, 'cargo build\n  --release');
    assert.equal(rows[1].startedAt, 1500);
  });

  test(`${name}: Stop, then Stopping… until the task ends or the stop is given up`, () => {
    const rowsOf = (tasks) => r.runningRows({ running: false, background_tasks: tasks }, []);
    const fg = r.runningRows({ running: true, turn: 3 }, [call('c1', 'Bash', { command: 'cargo build' })])[0];
    assert.equal(r.stopState(fg, {}), 'none');
    let rows = rowsOf([task('b1'), task('b2')]);
    assert.deepEqual(rows.map((x) => r.stopState(x, {})), ['stop', 'stop']);

    // Clicked: Stopping… on the click alone, only for that row.
    let asked = r.askStop({}, 'b1', 10_000);
    assert.deepEqual(rows.map((x) => r.stopState(x, asked)), ['stopping', 'stop']);
    // A status from before the click: still Stopping… (and nothing changes).
    assert.equal(r.nextAsked(asked, rows, 11_000), asked);
    // The status says it's stopping: seen.
    rows = rowsOf([task('b1', { stopping: true }), task('b2')]);
    asked = r.nextAsked(asked, rows, 12_000);
    assert.equal(asked.b1.seen, true);
    assert.equal(r.stopState(rows[0], asked), 'stopping');
    // The task ended (its task_notification): the row is gone and forgotten.
    rows = rowsOf([task('b2')]);
    asked = r.nextAsked(asked, rows, 13_000);
    assert.deepEqual(asked, {});

    // Given up (Claude Code refused, or didn't end it): the status stops saying stopping, Stop is back.
    rows = rowsOf([task('b2', { stopping: true })]);
    asked = r.nextAsked(r.askStop({}, 'b2', 20_000), rows, 20_500);
    rows = rowsOf([task('b2')]);
    asked = r.nextAsked(asked, rows, 21_000);
    assert.deepEqual(asked, {});
    assert.equal(r.stopState(rows[0], asked), 'stop');
    // Never said stopping (refused at once): Stop is back after ASKED_UNSEEN_MS.
    asked = r.askStop({}, 'b2', 30_000);
    assert.equal(r.nextAsked(asked, rows, 30_000 + r.ASKED_UNSEEN_MS - 1), asked);
    assert.deepEqual(r.nextAsked(asked, rows, 30_000 + r.ASKED_UNSEEN_MS), {});
    // The request failed: Stop at once.
    assert.deepEqual(r.stopFailed(r.askStop({}, 'b2', 1), 'b2'), {});
  });

  test(`${name}: background tasks show between turns`, () => {
    const rows = r.runningRows({ running: false, background_tasks: [task('b1')] }, [call('c9', 'Bash', { command: 'x' })]);
    assert.deepEqual(rows.map((x) => x.text), ['b1']);
  });
}

test('the phone has the same rules', async () => {
  const fs = await import('node:fs');
  const body = (p) => {
    const s = fs.readFileSync(new URL(p, import.meta.url), 'utf8');
    return s.slice(s.indexOf('/** A task as the chat status lists it. */'));
  };
  assert.equal(body('../../mobile/lib/runningRules.ts'), body('./runningRules.ts'));
});
