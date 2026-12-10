import assert from 'node:assert/strict';
import { test } from 'node:test';
import { afterClean, keptText } from './cleanupOutcome.ts';

const lane = (over) => ({ lane: 'done', path: '/l/done', status: 'cleaned', items: [], bytes: 0, ...over });
const report = (lanes) => ({ dry_run: false, lanes, bytes: lanes.reduce((n, l) => n + l.bytes, 0) });

test('a cleanup that deleted everything stays quiet', () => {
  const done = afterClean(report([lane({ items: [{ path: 'target/debug', bytes: 2000 }], bytes: 2000 })]));
  assert.equal(done.quiet, true);
  assert.equal(done.message, 'Deleted 2.0 KB of build output.');
});

test('what was kept in the trash is shown with where it is', () => {
  const reason = 'it was moved out to .pons-trash/done/x1 and kept there: it holds .git';
  const done = afterClean(report([lane({ left: [{ path: 'target/debug', reason }] })]));
  assert.equal(done.quiet, false);
  assert.match(done.message, /^Nothing was deleted\./);
  assert.match(done.message, /Kept, not deleted: target\/debug \(it was moved out to \.pons-trash\/done\/x1/);
});

test('a lane that got busy is said to be left alone, with why', () => {
  const done = afterClean(report([lane({ status: 'skipped', reason: 'an agent is running in it' })]));
  assert.equal(done.quiet, false);
  assert.match(done.message, /Lane done was left alone: an agent is running in it\./);
});

test('kept entries from settings read plainly, with their lane', () => {
  assert.equal(keptText([]), '');
  assert.equal(
    keptText([{ lane: 'done', path: 'target/debug', reason: 'r1' }, { path: '.pons-trash/done/x', reason: 'r2' }]),
    'Kept, not deleted: target/debug in lane done (r1), .pons-trash/done/x (r2).',
  );
});
