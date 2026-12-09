import assert from 'node:assert/strict';
import { test } from 'node:test';
import { currentWaivers, reviewVersion, waiverArgs } from './laneApprovals.ts';

test('waivers follow the reviewed content and parent, including a late confirmation', () => {
  const version = reviewVersion({ tree_id: 'shown', base_commit_id: 'base' });
  const saved = { repo: '/a', lane: 'fix', version, findings: ['config:1'] };
  assert.deepEqual(currentWaivers(saved, '/a', 'fix', version), ['config:1']);
  for (const changed of [{ tree_id: 'edited', parent_id: 'base' }, { tree_id: 'shown', parent_id: 'synced' }]) {
    assert.deepEqual(currentWaivers(saved, '/a', 'fix', changed), []);
    // A dialog opened on the old review can finish after the new one arrives.
    assert.deepEqual(currentWaivers({ ...saved }, '/a', 'fix', changed), []);
  }
  assert.deepEqual(currentWaivers(saved, '/b', 'fix', version), []);
  assert.deepEqual(currentWaivers(saved, '/a', 'other', version), []);
  assert.deepEqual(currentWaivers(saved, '/a', 'fix', null), []);
  assert.deepEqual(waiverArgs(saved.findings, version), { allow_secrets: ['config:1'], waived_version: version });
  assert.throws(() => waiverArgs(saved.findings, null), /Refresh the review/);
  assert.deepEqual(waiverArgs([]), { allow_secrets: [], waived_version: null });
});
